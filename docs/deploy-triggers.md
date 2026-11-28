# Deploy triggers: CI builds, a URL deploys

CI builds and pushes an image to GHCR, then calls a URL. The URL runs ikit on the deploy
box, which pulls the image and recreates the service. There are two modes, picked per env:

| | dev: **float** | uat: **release**, prod: **promote** |
|---|---|---|
| When | every merge to `main` | uat: a `v1.4.0` tag. prod: a manual workflow run with `version: 1.4.0`, after approval |
| Image | `:latest` | `:1.4.0@sha256:…` |
| ikit | `ikit apply --pull <svc>` | `ikit svc deploy <svc> --version 1.4.0 [--digest …]` |
| Rollback | none (redeploy an older `:sha-<short>` by hand) | automatic on a failed apply; by hand with `svc deploy --version <older>` |
| Builds | one per merge | **one per release**: prod runs the digest UAT tested |

Files: `deploy/triggers/ikit-deploy.sh` (the deploy script),
`ikit-deploy.conf.example` (allowlist), `hooks.example.json` (adnanh/webhook hooks),
`github/build.yml` and `github/deploy-prod.yml` (app repo workflows).

## Dev: float on `:latest`

`ikit apply` never pulls an image the host already has, so a new `:latest` push changes
nothing by itself: the plan is empty and the cached image is reused. `apply --pull` fixes
that:

```bash
ikit --wl wl-regere-dev-007 apply --pull launchpad --yes
#   pulled launchpad (ghcr.io/regere-ai/launchpad:latest): 6725a7dc7a44 → bb142a9c18ac, recreated
```

- It runs `docker compose pull <svc>` (after the registry logins), then `up`, which
  recreates only containers whose image changed. The run is recorded in `ikit wl runs`.
- `--pull` without services pulls every service in the workload.
- It's refused in envs listed in `require_digest_envs` (org `config.yaml`): those deploy
  pinned versions only.

## UAT and prod: pinned versions

```bash
# CI pushed ghcr.io/regere-ai/launchpad:1.4.0 with digest sha256:9f…
ikit --wl wl-regere-uat-001 svc deploy launchpad --version 1.4.0 \
  --image ghcr.io/regere-ai/launchpad:1.4.0 --digest sha256:9f… --yes
# Promote to prod: same version, no image or digest. It must already be in the registry.
ikit --wl wl-regere-prod-001 svc deploy launchpad --version 1.4.0 --yes
```

`svc deploy`:

1. **Registers** `launchpad@1.4.0` if the registry lacks it. The spec (env, ports, volumes)
   is copied from the version the service runs now. Without `--image`, the image is the
   current repository tagged `1.4.0`.
2. **Pins** it. `--digest` is stored as given; without it, the digest is resolved from the
   tag (`docker buildx imagetools`).
3. **Refuses a moved tag.** If 1.4.0 is already pinned to another digest, or registered with
   another image, nothing is deployed.
4. **Switches** the service to exactly 1.4.0 and applies (only that service is recreated,
   health checks are waited for).
5. **Rolls back** if the apply fails: the previous version is put back and applied. A
   version this call registered is then removed again, so a retry with the right digest
   works. `--no-rollback` leaves the failed version in place.

Every version becomes a registry row. `ikit registry version prune <svc> --keep 10` removes
old ones that no workload runs.

## The flow

```
merge to main ──► build.yml: push :latest + :sha-abc1234 ──► POST /hooks/ikit-deploy-dev
                                                             └► ikit apply --pull <svc>
tag v1.4.0 ─────► build.yml: refuse if :1.4.0 exists, push :1.4.0 + :sha-…
                  digest = build-push-action output        ──► POST /hooks/ikit-deploy-uat
                                                             └► ikit svc deploy --version 1.4.0 --digest …
"deploy-prod" ──► approval (environment: production)       ──► POST /hooks/ikit-deploy-prod
 version=1.4.0                                               └► ikit svc deploy --version 1.4.0
```

`ikit-deploy.sh <env> <service> [version] [digest] [run]`:

- **Allowlist.** Only `<env> <service>` lines in `ikit-deploy.conf` can be deployed. Each
  line names the workload, the mode (`pull`, `release`, `promote`) and the image repository.
  The request never chooses a workload, an image repository or a command.
- **Inputs are validated:** names, an `x.y.z` version and a `sha256:` digest only. Each hook
  fixes its env as a constant argument, so the dev URL can't deploy to prod.
- **Mode rules:** `pull` takes no version, `release` needs a version and a digest, `promote`
  needs a version that is already pinned in the registry.
- **One at a time, latest wins.** A lock per env and service serializes requests. A request
  whose CI run number is older than the last one deployed is skipped.
- **Result:** the script exits non-zero on failure. With `GCHAT_WEBHOOK` set, it posts a
  Google Chat message either way.
- **Fast response:** with `include-command-output-in-response: false`, the webhook answers
  at once and the deploy runs in the background, so CI doesn't wait up to 15 minutes.

## Setting up the deploy box (once)

1. Install ikit, then clone the org so the box and people share one state, serialized by the
   remote lock: `ikit org clone s3://…/ikit/state/regere` ([team.md](team.md)).
2. Give the box its own key: `ikit identity create` on the box, then on a machine that can
   read the secrets: `ikit org secrets grant <box key> --as deploy-box --env dev` (and
   `--env uat`, `--env prod` once those deploy from it). Revoke it when the box is retired:
   `ikit org secrets revoke deploy-box`. On a headless box, pass `--identity-file` or set
   `IKIT_IDENTITY_FILE`.
3. Log the target into GHCR with a read-only token (fine-grained PAT with `read:packages`):
   `ikit registry login ghcr.io --username <bot>`.
4. In the `webhooks` repo: copy `ikit-deploy.sh`, write `ikit-deploy.conf`, add the hooks
   from `hooks.example.json` (the daemon must run with `-template` for `getenv`), and set
   `IKIT_DEPLOY_{DEV,UAT,PROD}_SECRET` and `GCHAT_WEBHOOK` in its environment.
5. In each app repo: add `build.yml` and `deploy-prod.yml`, the secrets `IKIT_DEPLOY_URL`
   and `IKIT_DEPLOY_{DEV,UAT,PROD}_SECRET`, and required reviewers on the `production`
   environment.
6. In the org's `config.yaml`: `require_digest_envs: [uat, prod]`, so floating tags can't
   reach those envs even by hand.

## Things that are not in the image

A release can need a seed, hook or env change that isn't part of the image. Keep those in
the deploy repo (`deploy/regere`) and name the image version they need in the release
notes (`ikit registry version set <svc> <v> --notes …`). Apply them before promoting.
