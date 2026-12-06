#!/bin/sh
# ikit:
#   name: authrs-seed-tenant
#   description: Create a tenant, its admin and role in authrs (the image's /app/seed)
#   runs_on: target
#   params:
#     SEED_TENANT_ID: { value: siemens_energy }
#     SEED_TENANT_NAME: { value: Siemens Energy }
#     SEED_ADMIN_EMAIL: { value: tech@regere.ai }
#     SEED_ADMIN_PASSWORD: { value: "", secret: true }
#     SEED_ROLE_NAME: { value: Super Admin }
#   timeout: 300
#
# Run once per tenant, e.g. the builder tenant and the customer's:
#   ikit script run authrs-seed-tenant --param SEED_ADMIN_PASSWORD=... 
#   ikit script run authrs-seed-tenant --param SEED_TENANT_ID=builder --param SEED_TENANT_NAME=Builder \
#     --param "SEED_ROLE_NAME=Builder Developer Admin" --param SEED_ADMIN_PASSWORD=...
set -eu
: "${SEED_ADMIN_PASSWORD:?give the admin password: --param SEED_ADMIN_PASSWORD=...}"
export SEED_TENANT_ID SEED_TENANT_NAME SEED_ADMIN_EMAIL SEED_ADMIN_PASSWORD SEED_ROLE_NAME
docker compose -p "$IKIT_WORKLOAD" exec -T \
	-e SEED_TENANT_ID -e SEED_TENANT_NAME -e SEED_ADMIN_EMAIL -e SEED_ADMIN_PASSWORD -e SEED_ROLE_NAME \
	authrs /app/seed
