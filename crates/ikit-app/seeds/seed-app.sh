#!/usr/bin/env bash
# ikit:
#   name: seed-app
#   description: Register the platform services in launchpad, and seed authrs tenants and the core tenant (built into ikit; safe to re-run)
#   runs_on: target
#   params:
#     TENANT: { from: service.dwigital-shell.env.TENANT, default: siemens_energy }
#     TENANT_NAME: { value: "Siemens Energy" }
#     ADMIN_EMAIL: { from: service.authrs.env.SEED_ADMIN_EMAIL, required: false }
#     ADMIN_PASSWORD: { from: service.authrs.env.SEED_ADMIN_PASSWORD, required: false }
#     CORE_URL: { from: service.core.internal_url, required: false }
#     CORE_DATABASE_URL: { from: service.core.env.DATABASE_URL, required: false }
#     CORE_DB_USER: { from: service.core.env.DB_USER, required: false }
#     CORE_DB_PASSWORD: { from: service.core.env.DB_PASSWORD, required: false }
#     CORE_DB_NAME: { from: service.core.env.DB_NAME, required: false }
#     KIT_URL: { from: service.service-kit.internal_url, required: false }
#     KIT_DATABASE_URL: { from: service.service-kit.env.DATABASE_URL, required: false }
#     PG_HOST: { from: service.postgres.host, default: postgres }
#     LAUNCHPAD_PUBLIC_URL: { from: service.launchpad.public_url, required: false }
#     AUTHRS_URL: service.authrs.internal_url
#     WORKFLOW_URL: { from: service.workflow-engine.internal_url, required: false }
#     DECISION_HUB_URL: { from: service.decision-hub.internal_url, required: false }
#     PLATFORM_GW_URL: { from: service.launchpad.env.PLATFORM_GW_URL, required: false }
#     LOAD_OPTIMIZER_URL: { from: service.load-optimizer.internal_url, required: false }
#     SIMULATION_URL: { from: service.simulation-service-v2.internal_url, required: false }
#     YARD_RECOM_URL: { from: service.yard-recom.internal_url, required: false }
#     MESSAGE_FLOW_URL: { from: service.message-flow.internal_url, required: false }
#     COMMON_SERVICES_URL: { from: service.common-services.internal_url, required: false }
#     SOCKUDO_URL: { from: service.sockudo.public_url, required: false }
#   timeout: 600
#   attach:
#     hook: seed
#     phase: post-apply
#     services: [authrs, launchpad]
#
# Built into ikit (crates/ikit-app/seeds): every org has it, and ikit attaches it as a
# post-apply hook to any workload running authrs and launchpad. Every seed upserts, so
# re-running it is safe; launchpad's upsert also rewrites each service's base_url, which
# repoints a database restored from another stack.
#
# - launchpad: one row per backend the workload runs, so /proxy/<slug>/ reaches it. Core is
#   the `core` service or, in registries that call it that, `service-kit`. Platform services
#   go through platform-gw (<gateway>/<slug>) when launchpad has PLATFORM_GW_URL, else to the
#   ones this workload runs. Launchpad itself (slug "") once it has a public URL (`ikit open`,
#   or override LAUNCHPAD_PUBLIC_URL with the domain it is exposed on).
# - authrs: tenants `builder` and TENANT with the first login's admin (authrs's
#   SEED_ADMIN_EMAIL/SEED_ADMIN_PASSWORD: the workload's First login card). Skipped, with a
#   note, until those are set.
# - core: TENANT, row-level security, in core's own database.
set -euo pipefail
dc() { docker compose -p "$IKIT_WORKLOAD" -f compose.yaml -f secrets.compose.yaml "$@"; }

core_svc="" core_url=""
if [ -n "${CORE_URL:-}" ]; then core_svc=core core_url=$CORE_URL
elif [ -n "${KIT_URL:-}" ]; then core_svc=service-kit core_url=$KIT_URL; fi

rows=""
row() { # slug name url type
  [ -n "$3" ] || return 0
  rows="${rows:+$rows,
}  {\"slug\":\"$1\",\"name\":\"$2\",\"base_url\":\"${3%/}\",\"service_type\":\"$4\",\"docker_image\":\"\",\"tag\":\"\"}"
}
GW=${PLATFORM_GW_URL:-}
GW=${GW%/}
platform() { # slug name own-url
  if [ -n "$GW" ]; then row "$1" "$2" "$GW/$1" platform; else row "$1" "$2" "$3" platform; fi
}
row authrs "Auth" "$AUTHRS_URL" other
row "" "Launchpad" "${LAUNCHPAD_PUBLIC_URL:-}" other
row core "Core" "$core_url" framework
row workflow "Workflow Engine" "${WORKFLOW_URL:-}" other
row decision-hub "Decision-Hub" "${DECISION_HUB_URL:-}" platform
platform load-optimizer "Load Optimizer" "${LOAD_OPTIMIZER_URL:-}"
platform simulation "Simulation" "${SIMULATION_URL:-}"
platform yard-recom "Yard-Recommendation" "${YARD_RECOM_URL:-}"
platform message-flow "Message-Flow" "${MESSAGE_FLOW_URL:-}"
if [ -n "$GW" ]; then row common-service "Common Service" "$GW" platform
else row common-service "Common Service" "${COMMON_SERVICES_URL:-}" platform; fi
row socket "Sockudo" "${SOCKUDO_URL:-}" platform

echo "== launchpad: service registry"
out=$(SEED_SERVICES="[
$rows
]" dc exec -T -e SEED_SERVICES launchpad /app/seed 2>&1) || { echo "$out"; exit 1; }
echo "$out"
# Launchpad reads its registry at startup; its seed reloads it, but an older image doesn't
# (yotta-infra's init.sh recreated the stack for that), so restart launchpad when it didn't.
case $out in
  *"registry reloaded"*) ;;
  *) echo "== launchpad: restarting to load the registry"; dc restart launchpad ;;
esac

if [ -z "${ADMIN_EMAIL:-}" ] || [ -z "${ADMIN_PASSWORD:-}" ]; then
  echo "== authrs, core: skipped (no first login yet: set it on the workload's Summary tab, or authrs's SEED_ADMIN_EMAIL and SEED_ADMIN_PASSWORD)"
  exit 0
fi
seed_tenant() { # id name role
  echo "== authrs: tenant $1"
  SEED_TENANT_ID="$1" SEED_TENANT_NAME="$2" SEED_ROLE_NAME="$3" \
    SEED_ADMIN_EMAIL="$ADMIN_EMAIL" SEED_ADMIN_PASSWORD="$ADMIN_PASSWORD" \
    dc exec -T -e SEED_TENANT_ID -e SEED_TENANT_NAME -e SEED_ROLE_NAME \
      -e SEED_ADMIN_EMAIL -e SEED_ADMIN_PASSWORD authrs /app/seed
}
seed_tenant builder Builder "Builder Developer Admin"
seed_tenant "$TENANT" "$TENANT_NAME" "Super Admin"

[ -n "$core_svc" ] || { echo "seeded: launchpad services, tenants builder and $TENANT (no core service)"; exit 0; }
db_url=${CORE_DATABASE_URL:-${KIT_DATABASE_URL:-}}
if [ -z "$db_url" ] && [ -n "${CORE_DB_USER:-}" ]; then
  db_url="postgresql://$CORE_DB_USER:$CORE_DB_PASSWORD@$PG_HOST:5432/$CORE_DB_NAME"
fi
[ -n "$db_url" ] || { echo "== core: skipped (no database URL for $core_svc)"; exit 0; }
echo "== core: tenant $TENANT (rls)"
SEED_TENANT_ID="$TENANT" SEED_TENANT_STRATEGY=rls SEED_TENANT_COMMENT="$TENANT_NAME" \
  SEED_TENANT_DATABASE_URL="$db_url" \
  dc exec -T -e SEED_TENANT_ID -e SEED_TENANT_STRATEGY -e SEED_TENANT_COMMENT \
    -e SEED_TENANT_DATABASE_URL "$core_svc" /app/seed
echo "seeded: launchpad services, tenants builder and $TENANT"
