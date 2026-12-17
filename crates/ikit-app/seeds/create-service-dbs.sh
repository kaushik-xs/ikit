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
# Passwords reach psql through the environment (\getenv), never a command line. A row
# with an empty password is refused: the role is never given an empty one.
#
# Safe to re-run: roles and databases are created only when missing, and every other
# statement sets a state (owner, password) rather than adding to it. With IKIT_DRY_RUN=1
# (`ikit script run create-service-dbs --dry-run`) it changes nothing and prints one line
# per thing it would touch, `<kind> <name>: <what>`, which the console shows as a table.
set -eu
csv="$1"
# A postgres without a health check may still be in its first-start restart: wait up to 60s.
# The image's temporary init server listens on the socket only (listen_addresses=''), so
# a socket probe passes and then hits "shutting down"; only the real server answers on TCP.
tries=0
until pg_isready -q -h 127.0.0.1 -p "${PGPORT:-5432}" &&
  psql -X -tAq -d postgres -c 'SELECT 1' >/dev/null 2>&1; do
  tries=$((tries + 1))
  if [ "$tries" -ge 30 ]; then
    psql -X -tAq -d postgres -c 'SELECT 1' >/dev/null || true
    echo "postgres: cannot connect as ${PGUSER:-postgres} after 60s; nothing checked" >&2
    exit 1
  fi
  sleep 2
done
# The header line is skipped; values never contain commas (ikit refuses those). `|| [ -n ]`
# keeps a last line without a newline (a hand-written --csv file).
if [ "${IKIT_DRY_RUN:-}" = 1 ]; then
  tail -n +2 "$csv" | while IFS=, read -r db user pass || [ -n "$db" ]; do
    [ -n "$db" ] || continue
    if [ -z "$pass" ]; then echo "password $user: empty; would refuse $db"; continue; fi
    # psql substitutes :'u' only in what it reads, not in -c.
    role=$(echo "SELECT 1 FROM pg_roles WHERE rolname = :'u'" | psql -X -tAq -d postgres -v u="$user")
    base=$(echo "SELECT pg_get_userbyid(datdba) FROM pg_database WHERE datname = :'d'" | psql -X -tAq -d postgres -v d="$db")
    if [ "$role" = 1 ]; then echo "role $user: exists; would reset its password"; else echo "role $user: would create"; fi
    if [ -z "$base" ]; then echo "database $db: would create, owned by $user"
    elif [ "$base" = "$user" ]; then echo "database $db: exists, owned by $user"
    else echo "database $db: exists, owned by $base; would make $user its owner"; fi
  done
  exit 0
fi
tail -n +2 "$csv" | {
  rows=0
  refused=0
  while IFS=, read -r db user pass || [ -n "$db" ]; do
    [ -n "$db" ] || continue
    if [ -z "$pass" ]; then
      echo "refused: $db: DB_PASSWORD is empty (ikit svc set <service> --generate DB_PASSWORD)" >&2
      refused=$((refused + 1))
      continue
    fi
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
  [ "$refused" = 0 ] || { echo "$refused row(s) refused" >&2; exit 1; }
}
