# Run the platform workload from its images and .env files

This guide builds the `dev-platform` workload of the `regere` org: nine platform services
behind `platform-gw`, and their data services. The images are picked in the console, and each
service's settings come from its `.env`. Passwords and keys are new: ikit generates them, so
nothing is copied from another deployment.

| Group    | Service             | Image                                                 | Version |
|----------|---------------------|-------------------------------------------------------|---------|
| platform | platform-gw         | `ghcr.io/regere-ai/platform-gw`                       | 0.1.1   |
| platform | sockudo             | `sockudo/sockudo`                                     | 5.3.0   |
| platform | common-services     | `ghcr.io/regere-ai/common-services`                   | 1.0.3   |
| platform | yard-recom          | `ghcr.io/regere-ai/yard-recom`                        | 1.0.3   |
| platform | simulation-service  | `ghcr.io/regere-ai/simulation-service-v2`             | 0.1.5   |
| platform | simulation-worker   | `ghcr.io/regere-ai/simulation-service-v2-worker-1`    | 0.1.5, 3 replicas |
| platform | load-optimizer      | `ghcr.io/regere-ai/load-optimizer`                    | 1.0.13  |
| platform | message-flow        | `ghcr.io/regere-ai/message-flow`                      | 1.0.3   |
| platform | decision-hub        | `ghcr.io/regere-ai/decision-hub`                      | 1.0.3   |
| data     | postgres            | `postgres`                                            | 19.0    |
| data     | rabbitmq            | `rabbitmq`                                            | 4.4.2 (newest) |
| data     | valkey              | `valkey/valkey`                                       | 9.2.2 (newest) |

## Before you start

You need:

- **The org.** This guide uses `regere`, local only, with envs `dev`, `uat` and `prod`.
- **A target.** It runs on `ikit-vm` over `ssh ikit`.
- **A ghcr.io login** that can read the `regere-ai` packages:

  ```bash
  ikit registry login ghcr.io
  ```

  Use a classic token with `read:packages`.

Three services need S3 buckets and one needs an SQS queue. ikit creates them per workload,
once the org has resource backends for `dev`. Each service gets an IAM user of its own, held to
the `ikit-regere-boundary` policy:

```bash
B=arn:aws:iam::<account-id>:policy/ikit-regere-boundary
ikit res backend add aws-s3 --api s3 --profile backup-regere --per-service-keys --boundary $B
ikit res backend add aws-sqs --api sqs --profile backup-regere --per-service-keys --boundary $B
ikit res backend bind dev aws-s3 aws-sqs
```

## 1. Pick the images

**Services → Add service.** Under **Your packages on ghcr.io**, click the eight `regere-ai`
images:

- common-services
- decision-hub
- load-optimizer
- message-flow
- platform-gw
- simulation-service-v2
- simulation-service-v2-worker-1
- yard-recom

Add the rest under **Search Docker Hub**:

- **Postgres and rabbitmq:** pick them from the official data images.
- **valkey:** search for it and pick `valkey/valkey`.
- **Sockudo:** type `sockudo/sockudo` under **Or type an image**, then click **Add**.

**Picked (12)** lists them all. Click **Next**.

![Twelve images picked](images/platform-workload/1-pick-images.jpg)

## 2. For each image: version, details, .env

The console now asks about each image in turn. Each image has three steps.

1. **Version.** Choose the tag from the table above. Some images have newer date tags
   (`20261204.0.0`) that are listed first, so don't leave the newest picked.

   ![Choosing the version](images/platform-workload/2-version.jpg)

2. **Details.** Set **Category** to *platform*, or *data* for postgres, rabbitmq and valkey.
   Rename two of the images:
   - `simulation-service-v2` becomes `simulation-service`.
   - `simulation-service-v2-worker-1` becomes `simulation-worker`.

   Name the typed sockudo image `sockudo`.

3. **What it needs.** Fill **Ports** and **Depends on**, and paste the service's `.env`
   below into **Import a .env**.

   ![Ports and the .env](images/platform-workload/3-import-env.jpg)

### Where each .env comes from

The values come from `yotta-infra/new-app-dev-platform`: `docker-compose-platform-new.yml`
with `app.env`. Three kinds of value were changed on the way in:

- **Left empty:** every password, key and database or AMQP URL. ikit generates the secrets and
  builds the URLs, and an empty value is asked for per workload.
- **Removed:** the buckets, the SQS queue URL, the AWS keys and the `launchpad-headless-dev`
  URLs. Those belong to the running yotta deployment. Step 3 replaces them with the workload's
  own resources.
- **Added:** `GATEWAY_*` vars on each service that goes behind the gateway. ikit's `gw-seed`
  hook registers those services in platform-gw.

**platform-gw.** Ports `8080:proxy, 8081:ai, 9090:admin`. Depends on `postgres`.

```
GW_ADMIN_EMAIL=tech@regere.ai
GW_ADMIN_PASSWORD=
GW_AI__DEFAULT_MAX_TOKENS=4096
GW_DATABASE__URL=
GW_ENV=production
GW_MODE=all
GW_SECURITY__ENCRYPTION_KEY=
GW_SECURITY__KEY_PEPPER=
RUST_LOG=info
APP_TENANT=
APP_ALLOWED_IPS=
APP_KEY_SEED=
```

**sockudo.** Put `6002:http` under **Ports browsers use**. The compose file mounts a
`config.toml` into sockudo. This guide passes the same settings as `SOCKUDO_DEFAULT_APP_*` env
vars, so there is no file to mount.

```
RUST_LOG=info
PORT=6002
SOCKUDO_DEFAULT_APP_ID=notifications
SOCKUDO_DEFAULT_APP_KEY=
SOCKUDO_DEFAULT_APP_SECRET=
SOCKUDO_DEFAULT_APP_ENABLE_CLIENT_MESSAGES=false
SOCKUDO_DEFAULT_APP_MAX_CONNECTIONS=20000
SOCKUDO_DEFAULT_APP_MAX_CLIENT_EVENTS_PER_SECOND=100
```

**common-services.** Port `80:http`.

```
ALLOW_SELF_SIGNED=true
MAX_FILE_SIZE_LIMIT=10485760
PORT=80
SERVICE_CODE=common-services
SMTP_FROM=noreply@regere.ai
SMTP_HOST=smtp.zeptomail.in
SMTP_PASS=
SMTP_PORT=587
SMTP_USER=emailapikey
STORAGE_PROVIDER=s3
GATEWAY_SLUG=common-services
GATEWAY_UPSTREAM=http://common-services:80
GATEWAY_NAME=Common Services
GATEWAY_TIMEOUT_MS=120000
GATEWAY_STRIP_PREFIX=false
```

**yard-recom.** Port `3060:http`.

```
RUST_LOG=info
SERVER_HOST=0.0.0.0
SERVER_PORT=3060
GATEWAY_SLUG=yard-recom
GATEWAY_UPSTREAM=http://yard-recom:3060
GATEWAY_NAME=Yard Recommendation
GATEWAY_TIMEOUT_MS=30000
```

**simulation-service.** Port `8005:http`. Depends on `postgres`.

```
DATABASE_URL=
PORT=8005
S3_PRESIGNED_URL_EXPIRES_IN=3600
SQS_VISIBILITY_TIMEOUT_SECONDS=300
SQS_WAIT_TIME_SECONDS=10
STORAGE_PROVIDER=s3
WORKER_DELETE_FAILED_MESSAGE=false
WORKER_IDLE_SLEEP_SECONDS=1
GATEWAY_SLUG=simulation
GATEWAY_UPSTREAM=http://simulation-service:8005
GATEWAY_NAME=Simulation Service
GATEWAY_TIMEOUT_MS=30000
```

**simulation-worker.** No ports. Depends on `postgres, simulation-service`. It uses the same
`.env` as simulation-service, without the four `GATEWAY_*` lines.

**load-optimizer.** Port `3050:http`. Depends on `postgres`.

```
ASSET_UPLOAD_MAX_BYTES=5242880
BUFFER_DEFAULT_X=0.0
BUFFER_DEFAULT_Y=0.0
BUFFER_DEFAULT_Z=0.0
CG_MAX=0.60
CG_MIN=0.40
CG_SWAP_MAX_ITER=20
DATABASE_URL=
FLEET_CAP=1000
FLEET_PACKING_TOP_N=200
PRE_SCORE_PENALTY=1000000.0
RUST_LOG=warn
S3_PRESIGN_EXPIRY_SECS=3600
S3_TENANT=siemens
SERVER_HOST=0.0.0.0
SERVER_PORT=3050
GATEWAY_SLUG=load-optimizer
GATEWAY_UPSTREAM=http://load-optimizer:3050
GATEWAY_NAME=Load Optimizer
GATEWAY_TIMEOUT_MS=120000
```

**message-flow.** Ports `8080:http, 9090:admin`. Depends on `postgres, sockudo`. Email is off
because a fresh setup has no SMTP key. To turn it on, set `MF_CHANNELS__EMAIL__ENABLED=true`
and the password on the workload's Env tab.

```
MF_CHANNELS__EMAIL__ENABLED=false
MF_CHANNELS__EMAIL__FROM_ADDRESS=noreply@regere.ai
MF_CHANNELS__EMAIL__FROM_NAME=Message Flow
MF_CHANNELS__EMAIL__HOST=smtp.zeptomail.in
MF_CHANNELS__EMAIL__PASSWORD=
MF_CHANNELS__EMAIL__PORT=587
MF_CHANNELS__EMAIL__TLS=starttls
MF_CHANNELS__EMAIL__USERNAME=emailapikey
MF_CHANNELS__PUSH__VAPID_PRIVATE_KEY=
MF_CHANNELS__PUSH__VAPID_PUBLIC_KEY=
MF_CHANNELS__PUSH__VAPID_SUBJECT=mailto:noreply@regere.ai
MF_DATABASE__URL=
MF_GATEWAY__SUBSCRIBER_HEADER=x-user-id
MF_MODE=all
MF_QUEUE__BACKEND=none
MF_QUEUE__RABBITMQ__URL=
MF_REALTIME__ENABLED=true
MF_REALTIME__PUBLIC_PATH=rt
MF_STORAGE__PROVIDER=s3
RUST_LOG=message_flow=debug
GATEWAY_SLUG=message-flow
GATEWAY_UPSTREAM=http://message-flow:8080
GATEWAY_NAME=Message Flow
GATEWAY_TIMEOUT_MS=30000
```

**decision-hub.** Ports `8080:http, 9090:admin`. Depends on `postgres, rabbitmq`.

```
DH_DATABASE__URL=
DH_MODE=all
DH_QUEUE__RABBITMQ__URL=
RUST_LOG=decision_hub=debug,dh_triggers=debug,dh_evaluator=debug,dh_actions=debug,dh_worker=debug,dh_store=info
```

**postgres.** Port `5432:postgres`. Leave **Volumes** empty: ikit names the image's volume
`data`.

```
POSTGRES_USER=postgres
POSTGRES_PASSWORD=
POSTGRES_DB=postgres
```

**rabbitmq.** Port `5672:amqp`. The plain `rabbitmq` tag has no management UI. For the UI, use a
`-management` tag instead.

```
RABBITMQ_DEFAULT_USER=platform
RABBITMQ_DEFAULT_PASS=
```

**valkey.** Port `6379:redis`. No `.env`.

On the last image, click **Add the 12 services**.

### What ikit wired on its own

While adding the services, ikit filled in these values itself:

- **Databases.** Every empty database URL (`DATABASE_URL`, `DH_DATABASE__URL`,
  `MF_DATABASE__URL`, `GW_DATABASE__URL`) became a template over the workload's postgres. It
  comes with a generated `DB_PASSWORD`. On deploy, the `create-service-dbs` hook creates each
  service's database and user.
- **AMQP.** Every empty AMQP URL was built from rabbitmq's user and generated password.
- **Generated secrets.** `GW_SECURITY__ENCRYPTION_KEY`, `GW_SECURITY__KEY_PEPPER`, sockudo's app
  key and secret, and the postgres and rabbitmq passwords are generated per workload.

![The registry](images/platform-workload/4-registry.jpg)

## 3. Add what a .env can't say

The form has no fields for buckets, queues, references to other services, a command or
replicas. Add those with the CLI. `ikit registry version set` changes the version in place:

```bash
R="ikit --org regere registry version set"

$R common-services 1.0.3 --yes --need assets:s3 --optional-secret-env SMTP_PASS \
  --env-from STORAGE_BUCKET=resource:assets.name --env-from AWS_REGION=resource:assets.region \
  --env-from AWS_ACCESS_KEY_ID=resource:assets.access_key_id \
  --env-from AWS_SECRET_ACCESS_KEY=resource:assets.secret_access_key \
  --env-from STORAGE_ACCESS_KEY=resource:assets.access_key_id \
  --env-from STORAGE_SECRET_KEY=resource:assets.secret_access_key \
  --env-from BASE_URL=service:common-services.internal_url

$R load-optimizer 1.0.13 --yes --need assets:s3 \
  --env-from S3_BUCKET=resource:assets.name --env-from S3_REGION=resource:assets.region \
  --env-from AWS_ACCESS_KEY_ID=resource:assets.access_key_id \
  --env-from AWS_SECRET_ACCESS_KEY=resource:assets.secret_access_key

$R message-flow 1.0.3 --yes --need assets:s3 --optional-secret-env MF_CHANNELS__EMAIL__PASSWORD \
  --env-from MF_STORAGE__BUCKET=resource:assets.name --env-from MF_STORAGE__REGION=resource:assets.region \
  --env-from MF_STORAGE__ACCESS_KEY_ID=resource:assets.access_key_id \
  --env-from MF_STORAGE__SECRET_ACCESS_KEY=resource:assets.secret_access_key \
  --env-from MF_REALTIME__API_URL=service:sockudo.internal_url \
  --env-from MF_REALTIME__APP_ID=service:sockudo.env.SOCKUDO_DEFAULT_APP_ID \
  --env-from MF_REALTIME__KEY=service:sockudo.env.SOCKUDO_DEFAULT_APP_KEY \
  --env-from MF_REALTIME__SECRET=service:sockudo.env.SOCKUDO_DEFAULT_APP_SECRET

$R simulation-service 0.1.5 --yes --need assets:s3 --need jobs:sqs:visibility_timeout=300,dead_letter=10 \
  --env-from STORAGE_BUCKET=resource:assets.name --env-from SQS_QUEUE_URL=resource:jobs.url \
  --env-from AWS_REGION=resource:jobs.region --env-from AWS_ACCESS_KEY_ID=resource:jobs.access_key_id \
  --env-from AWS_SECRET_ACCESS_KEY=resource:jobs.secret_access_key

# The workers share the API's bucket, queue and database
$R simulation-worker 0.1.5 --yes --command "python /app/worker.py" --replicas 3 \
  --need assets=simulation-service.assets --need jobs=simulation-service.jobs \
  --env-from STORAGE_BUCKET=resource:assets.name --env-from SQS_QUEUE_URL=resource:jobs.url \
  --env-from AWS_REGION=resource:jobs.region --env-from AWS_ACCESS_KEY_ID=resource:jobs.access_key_id \
  --env-from AWS_SECRET_ACCESS_KEY=resource:jobs.secret_access_key \
  --env-from 'DATABASE_URL=template:postgresql://{{service:simulation-service.env.DB_USER}}:{{service:simulation-service.env.DB_PASSWORD}}@{{service:postgres.host}}:{{service:postgres.port}}/{{service:simulation-service.env.DB_NAME}}' \
  --remove-env DB_NAME --remove-env DB_USER --remove-env DB_PASSWORD

# No gateway API key until a tenant and its client addresses are set
$R platform-gw 0.1.1 --yes --optional-env APP_TENANT --optional-env APP_ALLOWED_IPS --secret-env APP_KEY_SEED
```

Check what is still asked:

```bash
ikit registry wire --all --dry-run
```

Four values are left:
- message-flow's two VAPID keys
- platform-gw's `GW_ADMIN_PASSWORD`
- platform-gw's `APP_KEY_SEED`

You type these when you create the workload.

## 4. Create the workload

**Workloads → Create a workload.** Pick environment **dev** and target **ikit-vm**, and name it
`dev-platform`.

![Where it runs](images/platform-workload/5-workload-where.jpg)

Pick the nine platform services and the three data services.

![Services picked](images/platform-workload/6-workload-services.jpg)

**Continue to values.** ikit fills in 124 of the 128 values: generated secrets, database and
AMQP URLs, and bucket fields marked *auto*. Use the **Pending** tab to find the four left, and
give each a new value:

- **VAPID key pair.** This is a P-256 pair in base64url: a 43-character private key and an
  87-character public key. A random string won't work. Generate one with
  `message-flow gen-vapid`, or with Python's `cryptography` (`ec.generate_private_key(ec.SECP256R1())`).
- **`GW_ADMIN_PASSWORD`.** A new password, for example `openssl rand -base64 18`.
- **`APP_KEY_SEED`.** 32 random bytes in hex: `openssl rand -hex 32`.

The values go to the org's encrypted secrets file. They aren't kept by the console or shown
in the log.

![Values](images/platform-workload/7-workload-values.jpg)

**Next.** Access reads **Nothing missing**: the ghcr.io login covers every image.

![Access](images/platform-workload/8-workload-access.jpg)

**Next** takes you to **Review**. Leave **Deploy when it's created** on, then click
**Create and deploy**.

![Review](images/platform-workload/9-workload-review.jpg)

The plan lists what the first deploy creates:
- four buckets
- the `simulation-service-jobs` queue
- five IAM users
- the 12 services
- two hooks: `service-dbs` before the services start, and `gw-seed` after

![The plan](images/platform-workload/10-deploy-plan.jpg)

## 5. If the first deploy stops at `service-dbs`

On a first start, the Postgres image runs a temporary server on its unix socket only, runs its
init and then shuts that server down. Earlier versions of `create-service-dbs` waited on the socket, so it could connect to the temporary server and then fail
with *the database system is shutting down*. The current script waits until Postgres
answers on TCP, which only the real server does, and ikit updates an org's unchanged copy on
the next deploy. If you still see this error (an edited copy, or an older ikit), don't click
**Clean up**: deploy again with **Deploy** on the workload, or from the CLI:

```bash
ikit --org regere --wl dev-platform apply -y
```

![First deploy failing on the hook](images/platform-workload/11-first-deploy-hook.jpg)

The second run creates the databases, starts everything and runs `gw-seed`.

## 6. Check it

Open the workload's **Services** tab. Every service reads *Running*, and simulation-worker
reads *3 of 3 up*:

![Running](images/platform-workload/12-running.jpg)

`gw-seed` registered the five services that declare `GATEWAY_SLUG`: `common-services`,
`load-optimizer`, `message-flow`, `simulation` and `yard-recom`. To check the gateway from
inside the workload's network:

```bash
ssh ikit 'docker exec dev-platform-sockudo-1 curl -s -o /dev/null -w "%{http_code}\n" http://platform-gw:8080/healthz'
```

That prints `200`. A call to `http://platform-gw:8080/yard-recom/health` without a key gets
`401`, which is correct: no API key has been issued yet.

To issue the apps' API key, set `APP_TENANT` and `APP_ALLOWED_IPS` on platform-gw's Env tab,
then deploy again. `gw-seed` derives the key from `APP_KEY_SEED`.

## 7. Reach the gateway's admin console

Port 9090 serves the admin console. Keep it off the internet: publish it on the VM's loopback
only, then reach it through SSH.

```bash
ikit --org regere registry version set platform-gw 0.1.1 --yes --public-port 9090:admin
ikit --org regere --wl dev-platform open      # platform-gw 9090 → http://localhost:10001 on the VM
ikit --org regere --wl dev-platform apply -y
```

Then tunnel to it from your machine and open `http://localhost:9193`:

```bash
ssh -N -L 9193:127.0.0.1:10001 ikit
```

`ikit open` keeps the port it picked (10001 here), and `ikit open --status` shows it. Sign in as
`GW_ADMIN_EMAIL` with `GW_ADMIN_PASSWORD`. That password is in the org's secrets: see
[read-org-secrets.md](read-org-secrets.md). The gateway reads it only while it has no admin
yet. Change it, and set up MFA, at first sign-in. **Services** in the console lists the five
routes `gw-seed` registered. For how routing works, see [platform-gateway.md](platform-gateway.md).
