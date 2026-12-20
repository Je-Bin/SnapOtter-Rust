//! Modele de permissions, aligne sur l'amont (apps/api/src/permissions.ts).

use std::collections::HashMap;
use std::sync::OnceLock;

/// Permissions des roles integres.
fn role_permissions() -> &'static HashMap<&'static str, Vec<&'static str>> {
    static ROLES: OnceLock<HashMap<&'static str, Vec<&'static str>>> = OnceLock::new();
    ROLES.get_or_init(|| {
        HashMap::from([
            (
                "admin",
                vec![
                    "tools:use",
                    "files:own",
                    "files:all",
                    "apikeys:own",
                    "apikeys:all",
                    "pipelines:own",
                    "pipelines:all",
                    "settings:read",
                    "settings:write",
                    "users:manage",
                    "teams:manage",
                    "features:manage",
                    "system:health",
                    "audit:read",
                    "compliance:manage",
                    "webhooks:manage",
                    "security:manage",
                ],
            ),
            (
                "editor",
                vec![
                    "tools:use",
                    "files:own",
                    "files:all",
                    "apikeys:own",
                    "pipelines:own",
                    "pipelines:all",
                    "settings:read",
                ],
            ),
            (
                "user",
                vec![
                    "tools:use",
                    "files:own",
                    "apikeys:own",
                    "pipelines:own",
                    "settings:read",
                ],
            ),
        ])
    })
}

/// Permissions effectives d'un role.
pub fn permissions_for_role(role: &str) -> Vec<String> {
    role_permissions()
        .get(role)
        .map(|list| list.iter().map(|p| p.to_string()).collect())
        .unwrap_or_default()
}

/// Toutes les permissions connues, tous roles integres confondus.
///
/// La creation d un role n accepte que ces permissions : la liste est donc
/// la reference partagee entre la validation et le refus "Invalid
/// permissions".
pub fn all_permissions() -> Vec<String> {
    let mut list: Vec<String> = role_permissions()
        .values()
        .flat_map(|list| list.iter().map(|permission| permission.to_string()))
        .collect();
    list.sort();
    list.dedup();
    list
}

/// Le role detient-il la permission ?
pub fn role_has(role: &str, permission: &str) -> bool {
    role_permissions()
        .get(role)
        .map(|list| list.iter().any(|p| *p == permission))
        .unwrap_or(false)
}

/// Niveau hierarchique d'un role (admin 3, editor 2, user 1).
pub fn role_level(role: &str) -> u8 {
    match role {
        "admin" => 3,
        "editor" => 2,
        "user" => 1,
        _ => 0,
    }
}
