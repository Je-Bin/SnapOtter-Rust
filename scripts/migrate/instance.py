#!/usr/bin/env python3
"""Migration des donnees de l'instance en service vers le port Rust.

L'amont range ses donnees dans un PostgreSQL embarque au conteneur et ses
fichiers dans /data/files. Le port les range dans une base SQLite et un
dossier de fichiers : ce script exporte les tables de l'amont, les importe
dans la base du port et recopie les fichiers.

    # export
    python3 scripts/migrate/instance.py dump --host homelab-vm --container snapotter \
        --out /tmp/snapotter-dump.json
    # import
    python3 scripts/migrate/instance.py import --dump /tmp/snapotter-dump.json \
        --db /data/snapotter.db
    # fichiers
    python3 scripts/migrate/instance.py files --host homelab-vm --container snapotter \
        --out /data/files
"""

import argparse
import json
import os
import sqlite3
import shlex
import subprocess
import sys

TABLES = [
    "users",
    "teams",
    "roles",
    "api_keys",
    "settings",
    "user_preferences",
    "user_files",
    "pipelines",
    "audit_log",
]


def run(command):
    """Execute une commande locale et renvoie sa sortie standard."""
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode != 0:
        raise SystemExit(
            "la commande a echoue : %s\n%s"
            % (" ".join(command), result.stderr.decode("utf-8", "replace")[:400])
        )
    return result.stdout.decode("utf-8", "replace")


def dump(args):
    """Exporte chaque table de l'amont au format JSON."""
    tables = {}
    for table in TABLES:
        query = "select coalesce(json_agg(t), '[]'::json) from %s t" % table
        remote = (
            "docker exec %s /usr/lib/postgresql/17/bin/psql -U postgres -d %s -At -c %s"
            % (args.container, args.database, shlex.quote(query))
        )
        raw = run(["ssh", args.host, remote])
        tables[table] = json.loads(raw.strip() or "[]")
        print("%s : %d lignes" % (table, len(tables[table])))
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(tables, handle, ensure_ascii=False)
    print("export ecrit dans %s" % args.out)


def import_dump(args):
    """Importe l'export dans la base SQLite du port."""
    with open(args.dump, encoding="utf-8") as handle:
        tables = json.load(handle)
    connection = sqlite3.connect(args.db)
    connection.execute("PRAGMA foreign_keys = OFF")
    try:
        for table, rows in tables.items():
            existing = {
                row[1]
                for row in connection.execute("PRAGMA table_info(%s)" % table).fetchall()
            }
            if not existing:
                print("%s : table absente du port, ignoree" % table)
                continue
            columns = [
                key
                for key in (rows[0].keys() if rows else [])
                if key in existing
            ]
            if not rows or not columns:
                continue
            placeholders = ", ".join(["?"] * len(columns))
            statement = "INSERT OR REPLACE INTO %s (%s) VALUES (%s)" % (
                table,
                ", ".join(columns),
                placeholders,
            )
            for row in rows:
                connection.execute(
                    statement,
                    [
                        json.dumps(row.get(column))
                        if isinstance(row.get(column), (dict, list))
                        else row.get(column)
                        for column in columns
                    ],
                )
            connection.commit()
            print("%s : %d lignes importees" % (table, len(rows)))
    finally:
        connection.close()


def files(args):
    """Recopie les fichiers de l'amont vers le port."""
    os.makedirs(args.out, exist_ok=True)
    run([
        "ssh",
        args.host,
        "docker exec %s tar -cf - -C /data/files . | tar -xf - -C %s"
        % (args.container, args.out),
    ])
    total = sum(
        os.path.getsize(os.path.join(root, name))
        for root, _dirs, names in os.walk(args.out)
        for name in names
    )
    print("fichiers recopies dans %s (%.1f Mio)" % (args.out, total / 1048576.0))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    dump_parser = sub.add_parser("dump", help="exporter les tables de l'amont")
    dump_parser.add_argument("--host", required=True)
    dump_parser.add_argument("--container", default="snapotter")
    dump_parser.add_argument("--database", default="snapotter")
    dump_parser.add_argument("--out", required=True)
    dump_parser.set_defaults(func=dump)

    import_parser = sub.add_parser("import", help="importer dans la base du port")
    import_parser.add_argument("--dump", required=True)
    import_parser.add_argument("--db", required=True)
    import_parser.set_defaults(func=import_dump)

    files_parser = sub.add_parser("files", help="recopier les fichiers")
    files_parser.add_argument("--host", required=True)
    files_parser.add_argument("--container", default="snapotter")
    files_parser.add_argument("--out", required=True)
    files_parser.set_defaults(func=files)

    args = parser.parse_args()
    args.func(args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
