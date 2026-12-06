#!/bin/sh
# ikit:
#   name: create-service-dbs
#   description: Create or update a role and database for every service with DB_NAME, DB_USER and DB_PASSWORD (safe to re-run)
#   runs_on: service:postgres
#   params:
#     PGUSER: { from: service.postgres.env.POSTGRES_USER, default: postgres }
#   input:
#     csv:
#       columns: [DB_NAME, DB_USER, DB_PASSWORD]
#   timeout: 300
#   attach: { hook: service-dbs, phase: post-data }
#   idempotent: true
#   dry_run: true
#
# ikit attaches it as the post-data hook `service-dbs` to every workload with postgres and a
# service that has DB_NAME, DB_USER and DB_PASSWORD (`attach:` above), so databases exist
# before the services that use them start. By hand:
#   ikit hook add service-dbs --script create-service-dbs --phase post-data
#
# Each row comes from one service's env (registry defaults, instance values, generated
# secrets). The role's password is reset to DB_PASSWORD on every run, so a regenerated
# secret (`ikit svc set <svc> --generate DB_PASSWORD`) takes effect on the next apply.
# Passwords reach psql through the environment (\getenv), never a command line.
#
# Safe to re-run: roles and databases are created only when missing. With IKIT_DRY_RUN=1
# (`ikit script run create-service-dbs --dry-run`) it only says what it would do.
set -eu
csv="$1"
rows=0
if [ "${IKIT_DRY_RUN:-}" = 1 ]; then
  tail -n +2 "$csv" | while IFS=, read -r db user pass; do
    [ -n "$db" ] || continue
    role=$(echo "SELECT 1 FROM pg_roles WHERE rolname = :'u'" | psql -X -tAq -d postgres -v u="$user" 2>/dev/null || true)
    base=$(echo "SELECT 1 FROM pg_database WHERE datname = :'d'" | psql -X -tAq -d postgres -v d="$db" 2>/dev/null || true)
    if [ "$role" = 1 ]; then echo "role $user: exists; would reset its password to DB_PASSWORD"; else echo "role $user: would create"; fi
    if [ "$base" = 1 ]; then echo "database $db: exists; would make $user its owner"; else echo "database $db: would create, owned by $user"; fi
  done
  exit 0
fi
# The header line is skipped; values never contain commas (ikit refuses those).
tail -n +2 "$csv" | {
  while IFS=, read -r db user pass; do
    [ -n "$db" ] || continue
    DB_NAME="$db" DB_USER="$user" DB_PASSWORD="$pass" \
      psql -X -q -v ON_ERROR_STOP=1 -d postgres <<'SQL'
\getenv db DB_NAME
\getenv usr DB_USER
\getenv pw DB_PASSWORD
SELECT format('CREATE ROLE %I LOGIN', :'usr')
  WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'usr') \gexec
SELECT format('ALTER ROLE %I LOGIN PASSWORD %L', :'usr', :'pw') \gexec
SELECT format('CREATE DATABASE %I OWNER %I', :'db', :'usr')
  WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = :'db') \gexec
SELECT format('ALTER DATABASE %I OWNER TO %I', :'db', :'usr') \gexec
SELECT format('GRANT ALL ON SCHEMA public TO %I', :'usr') \gexec
SQL
    # Migrations run as the owner; give it the public schema of its own database too.
    DB_USER="$user" psql -X -q -v ON_ERROR_STOP=1 -d "$db" <<'SQL'
\getenv usr DB_USER
SELECT format('ALTER SCHEMA public OWNER TO %I', :'usr') \gexec
SQL
    echo "ready: database $db owned by $user"
    rows=$((rows + 1))
  done
  echo "$rows database(s) ready"
}
