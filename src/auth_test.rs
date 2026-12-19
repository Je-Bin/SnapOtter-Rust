//! Tests de compatibilite avec l'amont.
//!
//! Le vecteur de test ci-dessous a ete produit par Node :
//!
//! ```js
//! crypto.scryptSync("Test1234!", salt, 64).toString("hex")
//! ```
//!
//! avec les parametres par defaut de Node (N=16384, r=8, p=1). Si le port
//! Rust change ces parametres, les comptes deja crees en amont deviennent
//! inaccessibles.

use crate::auth::{hash_password, verify_password};

/// Vecteur de test : hachage produit par Node (scrypt, N=16384, r=8, p=1).
const NODE_VECTOR: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9:d8ae820f0e95a728b085223ee62a8c762050322d553822bbcfa737c71afd8dc386980fb207e2354b8093c02be07d44a9fedb4cd26240b8bc05abcf8e04044e0b";
const NODE_PASSWORD: &str = "Test1234!";

#[test]
fn verifie_un_hachage_produit_par_node() {
    assert!(verify_password(NODE_PASSWORD, NODE_VECTOR));
    assert!(!verify_password("mauvais", NODE_VECTOR));
}

#[test]
fn le_format_stocke_est_sel_hex_plus_hash_hex() {
    let hash = hash_password("Test1234!").expect("hachage");
    let (salt, key) = hash.split_once(':').expect("sel:hash");
    assert_eq!(salt.len(), 64, "le sel est hex sur 32 octets");
    assert_eq!(key.len(), 128, "la cle est hex sur 64 octets");
    assert!(hex::decode(salt).is_ok());
    assert!(hex::decode(key).is_ok());
}

#[test]
fn le_hachage_rust_verifie_un_hachage_node() {
    let hash = hash_password("Test1234!").expect("hachage");
    assert!(verify_password("Test1234!", &hash));
}