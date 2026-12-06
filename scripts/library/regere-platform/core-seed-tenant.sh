#!/bin/sh
# ikit:
#   name: core-seed-tenant
#   description: Register a tenant with core (service-kit's /app/seed), row-level security in its own database by default
#   runs_on: target
#   params:
#     SEED_TENANT_ID: { value: siemens_energy }
#     SEED_TENANT_STRATEGY: { value: rls }
#     SEED_TENANT_COMMENT: { value: Siemens Energy }
#     SEED_TENANT_DATABASE_URL: service.service-kit.env.DATABASE_URL
#   timeout: 300
#
# Seed the tenant in authrs first (authrs-seed-tenant). The tenant's data goes in service-kit's
# own database unless SEED_TENANT_DATABASE_URL points elsewhere.
set -eu
export SEED_TENANT_ID SEED_TENANT_STRATEGY SEED_TENANT_COMMENT SEED_TENANT_DATABASE_URL
docker compose -p "$IKIT_WORKLOAD" exec -T \
	-e SEED_TENANT_ID -e SEED_TENANT_STRATEGY -e SEED_TENANT_COMMENT -e SEED_TENANT_DATABASE_URL \
	service-kit /app/seed
