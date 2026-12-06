#!/bin/sh
# ikit:
#   name: launchpad-seed-services
#   description: Register the workload's backends with launchpad, so /proxy/<slug>/ reaches them
#   runs_on: target
#   params:
#     AUTHRS_URL: { from: service.authrs.internal_url, required: false }
#     CORE_URL: { from: service.service-kit.internal_url, required: false }
#     WORKFLOW_URL: { from: service.workflow-engine.internal_url, required: false }
#     LOAD_OPTIMIZER_URL: { from: service.load-optimizer.internal_url, required: false }
#     SIMULATION_URL: { from: service.simulation-service-v2.internal_url, required: false }
#     YARD_RECOM_URL: { from: service.yard-recom.internal_url, required: false }
#     MESSAGE_FLOW_URL: { from: service.message-flow.internal_url, required: false }
#     DECISION_HUB_URL: { from: service.decision-hub.internal_url, required: false }
#     LAUNCHPAD_PUBLIC_URL: { value: "", required: false }
#   timeout: 300
#
# The launchpad image's own seeder (/app/seed, as yotta-infra/new-app-dev/init.sh runs it), fed
# one entry per backend this workload runs. Services it doesn't run are left out. Give
# LAUNCHPAD_PUBLIC_URL (e.g. https://ikit-ui.regere.ai) to also register launchpad itself
# (slug ""). The seeder upserts by slug, so it is safe to attach as a post-apply hook.
set -eu

entries=""
add() { # slug name url type
	[ -n "$3" ] || return 0
	entries="${entries:+$entries,}{\"slug\":\"$1\",\"name\":\"$2\",\"base_url\":\"$3\",\"service_type\":\"$4\",\"docker_image\":\"\",\"tag\":\"\"}"
}
add authrs "Auth" "${AUTHRS_URL:-}" other
add "" "Launchpad" "${LAUNCHPAD_PUBLIC_URL:-}" other
add core "Core" "${CORE_URL:-}" framework
add workflow "Workflow Engine" "${WORKFLOW_URL:-}" other
add load-optimizer "Load Optimizer" "${LOAD_OPTIMIZER_URL:-}" platform
add simulation "Simulation" "${SIMULATION_URL:-}" platform
add yard-recom "Yard-Recommendation" "${YARD_RECOM_URL:-}" platform
add message-flow "Message-Flow" "${MESSAGE_FLOW_URL:-}" platform
add decision-hub "Decision-Hub" "${DECISION_HUB_URL:-}" platform

[ -n "$entries" ] || { echo "no backends to register"; exit 0; }
SEED_SERVICES="[$entries]"
export SEED_SERVICES
echo "registering: $SEED_SERVICES"
docker compose -p "$IKIT_WORKLOAD" exec -T -e SEED_SERVICES launchpad /app/seed
