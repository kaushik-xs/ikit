#!/usr/bin/env bash
# Deploy one service of one env with ikit, for a URL trigger (adnanh/webhook or any runner).
# See docs/deploy-triggers.md for the whole flow and hooks.example.json for the hook.
#
#   ikit-deploy.sh <env> <service> [version] [digest] [run]
#
#   env, service  looked up in the allowlist ($IKIT_DEPLOY_CONF, default ./ikit-deploy.conf)
#   version       empty: float, `ikit apply --pull <service>` (dev: whatever :latest is now)
#                 x.y.z: `ikit svc deploy <service> --version x.y.z` (pinned, rolls back on
#                 failure)
#   digest        sha256:… of the version's image, as CI pushed it (release mode only)
#   run           CI run number; a request older than the last one deployed is skipped, so
#                 two pushes close together never end on the older build
#
# Allowlist lines: <env> <service> <workload> <mode> <image repository>
#   mode  pull     floating tag; version and digest must be empty
#         release  needs version and digest; registers the version (CI just built it)
#         promote  needs version, no digest; the version must already be in the registry
#                  (it went through the env before), so prod runs exactly what UAT ran
#
# Environment: IKIT (ikit binary), IKIT_ORG / IKIT_HOME / IKIT_IDENTITY_FILE as for ikit,
# IKIT_DEPLOY_STATE (default ./state) for locks and run numbers, GCHAT_WEBHOOK (optional)
# for a Google Chat message with the result.
set -euo pipefail

IKIT=${IKIT:-ikit}
CONF=${IKIT_DEPLOY_CONF:-$(dirname "$0")/ikit-deploy.conf}
STATE=${IKIT_DEPLOY_STATE:-$(dirname "$0")/state}
ENV_NAME=${1:-} SERVICE=${2:-} VERSION=${3:-} DIGEST=${4:-} RUN=${5:-}

die() { echo "ikit-deploy: $*" >&2; notify "failed: $*"; exit 1; }
notify() {
  [ -n "${GCHAT_WEBHOOK:-}" ] || return 0
  local text="ikit deploy ${SERVICE:-?} ${VERSION:-latest} → ${ENV_NAME:-?}: $1"
  curl -fsS -m 10 -H 'content-type: application/json' \
    --data "$(jq -n --arg t "$text" '{text: $t}')" "$GCHAT_WEBHOOK" >/dev/null || true
}

# Inputs come from an HTTP request: accept only plain names, versions and digests.
[[ $ENV_NAME =~ ^[a-z0-9-]{1,32}$ ]] || die "bad env"
[[ $SERVICE =~ ^[a-z0-9][a-z0-9-]{0,62}$ ]] || die "bad service"
[[ -z $VERSION || $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]] || die "bad version"
[[ -z $DIGEST || $DIGEST =~ ^sha256:[0-9a-f]{64}$ ]] || die "bad digest"
[[ -z $RUN || $RUN =~ ^[0-9]{1,12}$ ]] || die "bad run number"

line=$(awk -v e="$ENV_NAME" -v s="$SERVICE" '$1 == e && $2 == s { print; exit }' "$CONF")
[ -n "$line" ] || die "$SERVICE in $ENV_NAME is not in the allowlist"
read -r _ _ WL MODE REPO <<<"$line"

case "$MODE" in
  pull) [ -z "$VERSION$DIGEST" ] || die "$ENV_NAME floats on a tag; send no version or digest" ;;
  release) [ -n "$VERSION" ] && [ -n "$DIGEST" ] || die "$ENV_NAME needs a version and its digest" ;;
  promote) [ -n "$VERSION" ] && [ -z "$DIGEST" ] || die "$ENV_NAME promotes a tested version: send the version only" ;;
  *) die "unknown mode $MODE for $SERVICE in $ENV_NAME" ;;
esac

# One deploy per env and service at a time; ikit's own locks cover the rest.
mkdir -p "$STATE"
exec 9>"$STATE/$ENV_NAME-$SERVICE.lock"
flock 9
last_file=$STATE/$ENV_NAME-$SERVICE.run
if [ -n "$RUN" ] && [ -f "$last_file" ] && [ "$RUN" -lt "$(cat "$last_file")" ]; then
  echo "ikit-deploy: run $RUN is older than the last deployed run $(cat "$last_file"); skipped" >&2
  exit 0
fi

ik() { "$IKIT" --no-input --wl "$WL" "$@"; }
case "$MODE" in
  pull)
    out=$(ik -o json apply --pull "$SERVICE" --yes) || die "$(tail -n 3 <<<"$out")"
    summary=$(jq -r --arg s "$SERVICE" '
      if .pulled then (.pulled[] | select(.service == $s)
        | if .before == .after then "already newest (\(.after[7:19]))"
          else "updated \(.before[7:19] // "none") → \(.after[7:19])" end)
      else "nothing to apply" end' <<<"$out")
    ;;
  release)
    out=$(ik -o json svc deploy "$SERVICE" --version "$VERSION" \
      --image "$REPO:$VERSION" --digest "$DIGEST" --yes 2>&1) || die "$(tail -n 3 <<<"$out")"
    summary="runs $VERSION ($DIGEST)"
    ;;
  promote)
    registry=$(ik -o json svc show "$SERVICE" | jq -r .service.registry_service)
    "$IKIT" --no-input -o json registry show "$registry" \
      | jq -e --arg v "$VERSION" '.versions[] | select(.version == $v and .digest != null)' >/dev/null \
      || die "$registry@$VERSION is not a pinned version in the registry; release it to an earlier env (uat) first"
    out=$(ik -o json svc deploy "$SERVICE" --version "$VERSION" --yes 2>&1) || die "$(tail -n 3 <<<"$out")"
    summary="runs $VERSION"
    ;;
esac

[ -z "$RUN" ] || echo "$RUN" >"$last_file"
echo "ikit-deploy: $SERVICE $ENV_NAME on $WL: $summary"
notify "ok, $summary"
