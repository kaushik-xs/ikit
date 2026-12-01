#!/usr/bin/env bash
# Point an app workload at a platform workload on the same target, and deploy. What
# env-up.sh sets up for a new pair, for two that exist:
#
#   deploy/regere/env-connect.sh --app wl-regere-dev-007 --platform wl-regere-dev-008
#
# platform-gw and sockudo are published on the Docker bridge (if they aren't yet), the app
# gets the key derived from the platform's APP_KEY_SEED, and the seed hook learns sockudo's
# address. The platform is deployed again only if something in it changed. Data is kept.
set -euo pipefail

IKIT=${IKIT:-ikit}
APP="" PF="" BRIDGE_IP=172.17.0.1
DOCKER_NETS=172.16.0.0/12,192.168.0.0/16
while [ $# -gt 0 ]; do
  case "$1" in
    --app) APP=$2; shift ;;
    --platform) PF=$2; shift ;;
    --bridge-ip) BRIDGE_IP=$2; shift ;;
    *) echo "unknown option $1" >&2; exit 1 ;;
  esac
  shift
done
[ -n "$APP" ] && [ -n "$PF" ] || { echo "--app and --platform are required" >&2; exit 1; }

ik() { echo "+ ikit $*" >&2; $IKIT --no-input "$@"; }
bridge_port() { $IKIT --no-input --wl "$PF" svc list -o json \
  | jq -r --arg s "$1" --arg b "$BRIDGE_IP" 'first(.[] | select(.name == $s) | .publish[] | select(.bind == $b) | .host) // empty'; }

changed=0
for s in platform-gw:8080 sockudo:6002; do
  [ -n "$(bridge_port "${s%:*}")" ] || { ik svc publish "${s%:*}" --wl "$PF" "$BRIDGE_IP::${s#*:}"; changed=1; }
done
[ "$changed" = 0 ] || ik svc set platform-gw --wl "$PF" "APP_ALLOWED_IPS=$DOCKER_NETS"
gw=$(bridge_port platform-gw) so=$(bridge_port sockudo)
[ -n "$gw" ] && [ -n "$so" ] || { echo "platform-gw or sockudo isn't published in $PF" >&2; exit 1; }

seed=$($IKIT --no-input --wl "$PF" svc secret show platform-gw APP_KEY_SEED --yes)
export IKIT_SECRET_LAUNCHPAD_PLATFORM_GW_API_KEY="pgw_${seed:0:8}_${seed:8:40}"
unset seed
ik svc set launchpad --wl "$APP" "PLATFORM_GW_URL=http://$BRIDGE_IP:$gw"
ik svc set launchpad --wl "$APP" --secret PLATFORM_GW_API_KEY
unset IKIT_SECRET_LAUNCHPAD_PLATFORM_GW_API_KEY

# The seed hook, with its other params kept.
hook=$($IKIT --no-input --wl "$APP" hook list -o json | jq -c 'first(.[] | select(.script == "seed-app")) // empty')
if [ -n "$hook" ]; then
  args=()
  while IFS= read -r p; do args+=(--param "$p"); done < <(jq -r \
    '(.params // {}) | del(.PLATFORM_GW_URL, .SOCKUDO_URL) | to_entries[] | "\(.key)=\(.value)"' <<<"$hook")
  name=$(jq -r .name <<<"$hook")
  ik hook rm "$name" --wl "$APP" -y
  ik hook add "$name" --wl "$APP" --script seed-app --phase "$(jq -r .phase <<<"$hook")" \
    ${args[@]+"${args[@]}"} --param "SOCKUDO_URL=http://$BRIDGE_IP:$so"
fi

[ "$changed" = 0 ] || ik apply --wl "$PF" -y
ik apply --wl "$APP" -y
echo "$APP now uses $PF." >&2
