# Service resources (design)

Status: phases 1 and 1.5 implemented (November 2026): S3 buckets and SQS queues through the
`aws` provider, which also covers S3- and SQS-compatible servers at an `endpoint`, and
per-service IAM users on AWS. Choosing a backend per need is implemented too (December 2026),
except that no provider speaks `amqp` yet. Phases 2 and 3 are still proposals. Where phase 1 differs from the first draft of this design:

- The registry key is `needs`, not `resources`: a version's `resources` already holds CPU and
  memory limits.
- Backends and env bindings live in `state.db` (like storages), not `config.yaml`, and are
  managed with `ikit res backend add|list|show|rm|bind|unbind`.
- A need with `use` has no row of its own; it resolves to the owning service's resource when
  rendering. Adding the user without the owner is allowed; `plan` fails until the owner is there.
- Resources whose backend isn't known yet don't fail `sg add`: `plan` shows a blocker instead.
- External self-hosted servers (phase 3) work already, as `aws` backends with `--endpoint`.

A service often needs more than a container: a bucket for its files, a queue for its jobs, a
database of its own. Today ikit leaves these to the operator. This design lets a registry service
declare the resources it needs, and lets ikit create them, wire them into the service's env, and
track them in the org's state, with either a managed provider (AWS S3, SQS, …) or a self-hosted
one (RustFS, ElasticMQ, …).

## The problem today

Adding `simulation-service` and `simulation-worker` to `wl-acme-dev-002` needs:

- `STORAGE_BUCKET` and `SQS_QUEUE_URL` marked `(required)`, so someone creates a bucket and a queue
  by hand, then pastes their names in. Nothing records that they belong to the workload.
- AWS keys pasted in as secrets, copied from another service or another machine.
- A queue of its own. The obvious choice, `acme-dev-simulation-jobs`, is already
  polled by about three remote workers, so a laptop deploy would hand its jobs to them.
- `ikit destroy` and `ikit wl rm` know nothing about the bucket or queue, so they are left behind.

The `create-platform-dbs` shell hook is the same problem for databases: one Postgres database per
service, created by a script each workload has to carry.

## Goals

- A service declares what it needs; adding it to a workload is enough to get it.
- The same service definition runs on self-hosted backends on a laptop and managed ones in prod.
- Resources are in `state.db`, so they show in `plan`, travel with remote state, and are cleaned
  up deliberately rather than forgotten.
- Credentials are created or looked up by ikit and kept in the org's secret store, never pasted.
- Existing buckets and queues can be adopted without being recreated.

Not goals: a general infrastructure-as-code tool (VPCs, IAM beyond what a resource needs, DNS),
or hiding API differences. A service that speaks SQS gets an SQS-compatible queue; ikit does not
translate SQS into AMQP.

## Concepts

- **Resource**: something one service needs, with a name local to that service (`assets`,
  `jobs`), a `kind` and an `api`.
- **Kind**: `bucket`, `queue`, `database`. Later maybe `topic`, `cache`.
- **API**: the wire protocol the service's code speaks. This is the contract, not the vendor:

  | kind     | api          | managed                       | self-hosted              |
  |----------|--------------|-------------------------------|--------------------------|
  | bucket   | `s3`         | AWS S3, Cloudflare R2         | RustFS, MinIO, Garage    |
  | bucket   | `azure-blob` | Azure Blob Storage            | Azurite                  |
  | bucket   | `gcs`        | Google Cloud Storage          | fake-gcs-server          |
  | queue    | `sqs`        | AWS SQS                       | ElasticMQ                |
  | queue    | `amqp`       | Amazon MQ, CloudAMQP          | RabbitMQ                 |
  | database | `postgres`   | RDS, Cloud SQL, Azure PG      | a postgres data service  |

- **Backend**: an org-level place that provides one API, e.g. `aws-sqs` (SQS in ap-south-1 with
  profile `acme`) or `rustfs` (a RustFS service inside the workload).
- **Binding**: which backend serves an API for an env, with per-workload overrides.

## Declaring resources in the registry

A version's spec gets a `needs` list, next to `env` and `depends_on`. Env vars reach a
resource with `from: resource:<name>.<field>`, the same way `from: service:postgres.host` reaches
another service today (`resolve_ref` in `crates/ikit-provider/src/compose/render.rs` grows a
`resource:` branch).

```yaml
# simulation-service 0.0.0
needs:
  - name: assets
    kind: bucket
    api: s3
  - name: jobs
    kind: queue
    api: sqs
    options:
      visibility_timeout: 300
      dead_letter: { max_receive: 10 }
env:
  - { name: STORAGE_BUCKET,        from: "resource:assets.name" }
  - { name: SQS_QUEUE_URL,         from: "resource:jobs.url" }
  - { name: AWS_REGION,            from: "resource:jobs.region" }
  - { name: AWS_ACCESS_KEY_ID,     from: "resource:jobs.access_key_id",     secret: true }
  - { name: AWS_SECRET_ACCESS_KEY, from: "resource:jobs.secret_access_key", secret: true }
```

A service that works on another service's resource says so with `use`, instead of declaring its
own. The worker shares the service's queue and bucket:

```yaml
# simulation-worker 0.0.0
needs:
  - { name: assets, use: simulation-service.assets }
  - { name: jobs,   use: simulation-service.jobs }
```

`use` resolves like `service:` references: an instance name, or a registry service with exactly
one instance in the workload. Without the owner in the workload, `plan` fails and names it.

Fields each API exposes:

| api          | fields                                                                        |
|--------------|-------------------------------------------------------------------------------|
| `s3`         | `name`, `endpoint`, `region`, `url` (`s3://…`), `access_key_id`*, `secret_access_key`* |
| `sqs`        | `name`, `url`, `arn`, `endpoint`, `region`, `access_key_id`*, `secret_access_key`*, `dlq_url` |
| `amqp`       | `queue`, `vhost`, `url`*                                                      |
| `postgres`   | `name`, `host`, `port`, `user`, `password`*, `url`*                           |

`*` fields are secrets: they render into `secrets.compose.yaml`, never `compose.yaml`.
`endpoint` is empty for AWS itself and set for self-hosted backends (e.g. `http://rustfs:9000`),
so services that honour `AWS_ENDPOINT_URL` work against either.

A value set on the instance still wins over `from`, as it does today, so an operator can always
point one service at something ikit doesn't manage.

## Backends and bindings

Backends belong to the org and are kept in `state.db`:

```sh
ikit res backend add aws-s3    --api s3  --profile acme --region ap-south-1
ikit res backend add aws-sqs   --api sqs --profile acme --region ap-south-1
ikit res backend add nas-minio --api s3  --profile nas  --endpoint https://minio.lan:9000
ikit res backend bind dev  nas-minio aws-sqs
ikit res backend bind prod aws-s3 aws-sqs
```

- `provider` picks the driver; phase 1 has `aws`, which with `--endpoint` talks to any S3- or
  SQS-compatible server. `profile` reuses the existing `aws` profiles: keys on the profile, a
  named `~/.aws` profile, or the environment when omitted.
- An env's binding picks the backend per API for its workloads' new resources. A workload
  overrides one resource with `ikit res bind <service>.<resource> <backend>` while it is pending.
- Later, `mode: in-workload` (phase 2): the backend runs as a data service in each workload that
  needs it, added from the registry when the first resource bound to it is added.

The existing `storages` table stays for backups and remote state. A storage could later name a
bucket backend instead of its own provider settings; that is out of scope here.

## Choosing a backend per need

Implemented December 2026, except a provider for `amqp`: the API, `apis` lists and `when:`
exist, but `res backend add --api amqp` is refused until a RabbitMQ provider lands, so an `amqp`
need can't be put on anything yet. The registry only says what a service *can* use; the
choice belongs to the service as linked into a workload, i.e. to each container. When a service
is added to a workload, each of its needs is put on any backend that speaks a protocol the
service's code supports, and that choice is the workload service's own:

- the same registry service can be on RabbitMQ in one workload and on SQS in another;
- two instances of it in one workload (`sim-a`, `sim-b`) can each choose differently;
- different services in one workload can mix, e.g. `simulation-service.jobs` on RabbitMQ and
  `report-service.jobs` on SQS, one service's bucket on RustFS and another's on AWS S3.

The env's binding stays as the default for whatever isn't chosen. Choices are keyed
`<instance>.<need>` (the workload's service instance name, not the registry service).

**Protocols are not interchangeable.** Every S3-compatible store (AWS S3, RustFS, MinIO, Garage,
R2) can serve an `s3` need, but a queue service written for SQS can't be pointed at RabbitMQ.
So a need lists every API its code speaks, in order of preference:

```yaml
# simulation-service
needs:
  - { name: assets, kind: bucket, apis: [s3] }
  - { name: jobs,   kind: queue,  apis: [sqs, amqp] }
env:
  - { name: QUEUE_API,     from: "resource:jobs.api" }
  - { name: SQS_QUEUE_URL, from: "resource:jobs.url", when: sqs }
  - { name: AMQP_URL,      from: "resource:jobs.url", when: amqp, secret: true }
```

- `api: sqs` stays as shorthand for `apis: [sqs]`.
- `when: <api>` renders an env entry only when the need landed on that API. Every API exposes
  `api`, `name`, `url` and `endpoint`, so a service that switches on `resource:<need>.api` can
  read the rest without `when`.
- With `--need` on the CLI: `--need jobs:sqs|amqp:visibility_timeout=300`; `when:` is
  `--env-from AMQP_URL@amqp=resource:jobs.url`.
- A field read without `when` must exist on every API the need lists (`dlq_url` is SQS only, so
  it needs `when: sqs`). `when` names exactly one resource the `from` reads, and an API it speaks.
- A need nobody has chosen for yet is recorded with the first of its APIs the env binds (else
  its first API); `resource:<need>.api` follows the backend once one is chosen.

**Choosing.** The backend is picked when the service is added to the workload, per need:

```sh
ikit sg add platform --services simulation-service,simulation-worker \
  --backend simulation-service.jobs=rabbitmq \
  --backend simulation-service.assets=rustfs
```

Interactively, `sg add` / `svc add` ask about each need that more than one backend can serve,
the env's default first. In the console's Add services page, the Values step has a "Buckets and
queues" section: one select per need (up to eight), listing the backends that speak one of its
APIs, with the env's default as the first option:

```text
simulation-service · assets (bucket, s3)       [ dev's default: aws-s3 ▾ ]   aws-s3, rustfs, minio-nas
simulation-service · jobs   (queue, sqs|amqp)  [ dev's default: aws-sqs ▾ ]  aws-sqs, elasticmq, rabbitmq
```

MCP's `service_add` takes the same as `backends: {"<service>": {"<need>": "<backend>"}}`.

A need's backend is, in order:

1. the one chosen with `--backend` (or in the wizard), or later with `ikit res bind` (see
   [changing a choice](#choosing-a-backend-per-need) below);
2. else the env's binding for the first API in the need's `apis` that the env binds;
3. else none, and `plan` shows a blocker.

A backend whose API isn't in the need's `apis` is refused by `--backend` and `res bind`, and not
offered by the wizard. Env bindings stay keyed by API, so no new table is needed: the choice is
the existing `workload_resources.backend_id`, written when the resource is recorded.

**Shared needs.** A need with `use` has no choice: it follows the owner's backend, and moves
with it. A `use` need declares no APIs of its own, so what it may read is checked when rendering:
an env var reading a field the owner's API lacks fails `plan`, naming it. A user that works with
several APIs reads them with `when:` like the owner does.

**Changing a choice.** A workload service's backend can be changed at any time, with
`ikit res bind <instance>.<need> <backend>` or "Change backend" on the service in the console.

- *Pending* (never created): the choice is simply replaced, as today.
- *Ready* (exists, may hold data): the existing resource is **replaced**, not moved. ikit records a
  new `pending` resource on the new backend and marks the old one `orphaned`, replaced by the new
  one. Nothing is created, deleted or copied until `apply`.

`plan` shows the switch and what it costs:

```text
~ simulation-service.jobs  aws-sqs (sqs) → rabbitmq (amqp)
    + queue wl-acme-dev-002-simulation-service-jobs  (amqp via rabbitmq)
    - env SQS_QUEUE_URL   + env AMQP_URL   ~ env QUEUE_API sqs → amqp
    ~ recreates simulation-service, simulation-worker (uses simulation-service.jobs)
    ! wl-acme-dev-002-simulation-service-jobs on aws-sqs is kept, orphaned: ikit does not copy
      objects or messages. Drain or copy it, then `ikit res rm simulation-service.jobs --replaced`.
```

`apply` creates the new resource, re-renders the service's env for the new API (its `when:`
entries switch), and recreates the service's container and those of services that `use` it.

- **Data is not migrated.** A bucket's objects stay in the old bucket (copy them with `rclone` or
  `aws s3 sync` if needed); a queue's unread messages stay in the old queue. ikit does not stop
  producers first: drain the old queue, or accept losing what is in it.
- **The old resource is kept** and listed by `res list` as `orphaned (replaced by …)` until
  `ikit res rm <instance>.<need> --replaced` deletes it (a bucket must be empty) or, with
  `--keep`, forgets it. An adopted old resource is only ever forgotten. `wl rm` treats replaced
  resources like any other it created.
- **Switching back** to a backend that still holds the replaced resource reuses it (un-orphans
  it) instead of creating another.
- **Shared needs follow.** Services that `use` it move with it; if one of them doesn't speak the
  new API, the change is refused, naming it.
- **Credentials follow.** With per-service keys, the service's IAM policy is rewritten on the next
  apply to cover the new resource and drop the old one; an identity left with no resources is
  orphaned like today.

In `state.db` this needs one change to `workload_resources`: `UNIQUE (workload_id, service, name)`
becomes a partial unique index over rows that aren't replaced, plus a
`replaced_by INTEGER REFERENCES workload_resources (id)` column (a table rebuild in SQLite), and
the `api` CHECK grows the new APIs.

In the console, Buckets and queues shows replaced rows with status `…, replaced`, and has
"Put on another backend…" and "Remove what it replaced…".

**Still to build:**

- A provider for `amqp` (RabbitMQ, CloudAMQP: vhost, queue, user), then `azure-blob` and `gcs`.
  `resource_backends.api` still only allows `s3` and `sqs`; widen it with the provider.
- In-workload backends (phase 2) so RustFS, ElasticMQ and RabbitMQ can be chosen without running
  a server outside the workload.

## State

Three new tables in `state.db` (migration `0013_resources.sql`), so resources travel with remote
state like everything else:

```text
resource_backends   id, name, api, provider, profile, options_json {region, endpoint}, created_at
resource_bindings   env, api, backend_id
workload_resources  id, workload_id, service, name, api,
                    backend_id    (NULL until `res bind` or the first apply picks one),
                    external_id   (bucket or queue name),
                    outputs_json  (non-secret fields only known once it exists: url, arn, dlq_url),
                    origin        ('created' | 'adopted'),
                    status        ('pending' | 'ready'),
                    orphaned      (its service no longer needs it),
                    created_at, updated_at
```

Region, endpoint and credentials are read from the backend and its profile when rendering, so
they always match the backend; phase 1 stores no per-resource secrets. Per-service keys (phase
1.5) add a `service_identities` table; see [Credentials](#credentials).

`workloads/<wl>.yaml` gets a `resources:` map per service (id, backend, status), so the generated
spec shows what each service is wired to.

## Lifecycle

| command | what happens to resources |
|---|---|
| `ikit sg add` / `svc …` | Records resources as `pending`. Creates nothing yet. |
| `ikit plan` | Lists resources to create next to the compose changes: `+ queue wl-acme-dev-002-simulation-service-jobs (sqs via aws-sqs, for simulation-service.jobs)`. Values only known after creation render as `<created by ikit apply>`; a resource with no backend is a blocker. |
| `ikit apply` | Creates pending resources (or brings an existing one with that name in line), records each as soon as it exists, then renders compose with the real values. Safe to repeat. |
| `ikit svc rm` | Marks the service's own resources `orphaned`; nothing is deleted. |
| `ikit destroy` | Leaves resources alone: buckets and queues hold data. |
| `ikit wl rm` | Refused while the workload has resources ikit created, unless `--delete-resources` or `--keep-resources` (forgets them, leaves them in place). A bucket that still holds files stops `--delete-resources`; add `--empty-buckets` to delete them. `ikit org rm --destroy [--empty-buckets]` does this for every workload of an org, after destroying each with its volumes. |
| `ikit res list` / `show` | Resources of a workload or the org, with backend, status and origin. |
| `ikit res adopt <svc>.<name> <id>` | Records an existing bucket/queue/database (`origin: adopted`). Adopted resources are never deleted by ikit, only forgotten. |
| `ikit res rm <svc>.<name> [--keep]` | Deletes one orphaned resource (a bucket must be empty), or with `--keep` forgets it. |
| `ikit res bind <svc>.<name> <backend>` | Puts a pending resource on another backend than the env's; a ready one is replaced on the next apply (see [Choosing a backend per need](#choosing-a-backend-per-need)). |
| `ikit res rm <svc>.<name> --replaced [--keep]` | Deletes (or forgets) what a resource replaced when it was put on another backend. |

Later: drift (`ikit status --drift`) also reports resources that are recorded but missing, or
whose settings (visibility timeout, DLQ) differ from the spec.

With remote state, every command that creates or deletes a resource is a write: it holds the org
lock, so two SREs applying at once cannot create two queues for one service. If an apply fails
after creating a resource but before pushing, the next apply finds it by name and tags and
records it, instead of creating a second one.

## Where provisioning runs

- **Managed backends** (`provider: aws`, later `azure`, `gcp`): the ikit CLI calls the cloud API
  with the backend's profile. ikit's `object_store` dependency can read and write objects but
  cannot create buckets or queues, so this needs the provider SDKs (`aws-sdk-s3`,
  `aws-sdk-sqs`, `aws-sdk-iam` for scoped keys), behind a cargo feature per provider.
- **In-workload self-hosted backends**: the backend runs inside the target's Docker network,
  which the CLI may not reach (an SSH target like `acme-vm`). ikit renders a one-shot init
  service per backend into the compose file, e.g. `rustfs-init` running the `mc`/`aws` CLI to
  create buckets and access keys, or `elasticmq-init` creating queues. Services with resources on
  that backend wait for it with `depends_on: { <backend>-init: { condition:
  service_completed_successfully } }`. The init service's inputs come from `state.db`; its
  outputs (generated keys) are generated by ikit beforehand and passed in as secrets, so ikit
  knows them without reading them back. The same shape maps to a Job on Kubernetes targets.
- **External self-hosted backends** (`mode: external`, e.g. a MinIO on the NAS): the CLI calls the
  backend's API directly, like a managed one, when it is reachable from where ikit runs.

Each driver implements one trait in `ikit-provider`:

```rust
#[async_trait]
pub trait ResourceDriver {
    fn api(&self) -> Api;
    /// What `ensure` would do, without doing it.
    async fn plan(&self, want: &ResourceSpec, have: Option<&Recorded>) -> Result<ResourcePlan>;
    /// Create or update; returns the external id, outputs and secret outputs.
    async fn ensure(&self, want: &ResourceSpec, have: Option<&Recorded>) -> Result<Ensured>;
    /// Look up an existing resource to adopt it.
    async fn adopt(&self, id: &str) -> Result<Ensured>;
    async fn delete(&self, have: &Recorded) -> Result<()>;
}
```

In-workload drivers return their work as an init service for the renderer instead of doing it.

## Naming and tags

- Default names: `<workload>-<service>-<resource>`, e.g. `wl-acme-dev-002-simulation-service-jobs`.
  S3 bucket names are global, so buckets get a short random suffix
  (`wl-acme-dev-002-simulation-service-assets-7f3k2a`), stored in `external_id`. A resource can
  set `name:` in the workload to override.
- Every managed resource is tagged `ikit:org`, `ikit:workload`, `ikit:service`, `ikit:resource`.
  `res adopt` and crash recovery look resources up by these tags, and anything ikit created can be
  found in the cloud console without ikit.
- A dead-letter queue is a property of the queue resource (`dead_letter:`), named `<queue>-dlq`,
  not a separate resource.

## Credentials

- **Phase 1** (done): one key pair per backend, the credentials of its `aws` profile (keys on the
  profile, or a named `~/.aws` profile). The `access_key_id` and `secret_access_key` fields
  resolve to them. Simple, but every service on the backend gets the same keys, and they are
  usually the keys ikit provisions with, which can do far more than any service should.
- **Phase 1.5** (done): per-service credentials on AWS, below.
- **Later**: the same for self-hosted backends (RustFS and MinIO users and policies). ElasticMQ
  has no authentication, so services there keep the backend's keys.

### Per-service credentials (phase 1.5)

As built, with these differences from the text below: an identity is per service and
provisioning *profile* (the account ID is recorded once known, since it isn't known at `plan`);
a removed service's user is deleted by `ikit res keys rm <service>`, or by `res rm` of its last
own resource; and `res backend test` shows the provisioning identity but doesn't read the
boundary policy, which the provisioning policy doesn't allow.

On a backend with per-service keys, ikit creates an IAM user for each service that has resources
on it, allows that user exactly those resources, creates its access key and keeps the key in the
org's secret store. `resource:<name>.access_key_id` and `.secret_access_key` resolve to the
service's own key instead of the backend's, so registry specs don't change.

```sh
ikit res backend add aws-sqs --api sqs --profile regere --region ap-south-1 \
  --per-service-keys --boundary arn:aws:iam::123456789012:policy/ikit-regere-boundary
ikit res backend set aws-s3 --per-service-keys --boundary <arn>   # an existing backend
ikit res backend iam-policy aws-sqs   # the boundary and provisioning policies to apply yourself
```

**Who a user is for.** One IAM user per workload service and AWS account: a service with a bucket
and a queue on two backends of the same account gets one user covering both. The user covers the
service's own resources and the ones it shares with `use` (the worker gets the service's queue),
and adopted resources too: ikit only ever changes its users' policies, never a bucket or queue
policy. An adopted resource named outside the org's prefix (say `new-app-dev-…`) is also outside
the boundary below, so the user can't reach it until the boundary lists it; `iam-policy` prints
the boundary with the org's adopted resources included, and `plan` warns about ones missing.

**Names, path and tags.** User `<workload>-<service>` (cut to IAM's 64 characters with a short
hash when longer) under the path `/ikit/<org>/`, tagged `ikit:org`, `ikit:workload` and
`ikit:service`. Everything ikit creates in IAM is under that path.

**The user's policy.** One inline policy, `ikit-resources`, rewritten on each apply from the
service's resources:

| api | actions | on |
|---|---|---|
| `s3` | `s3:ListBucket`, `s3:GetBucketLocation` | the bucket |
| `s3` | `s3:GetObject`, `s3:PutObject`, `s3:DeleteObject`, `s3:AbortMultipartUpload` | `<bucket>/*` |
| `sqs` | `sqs:SendMessage`, `sqs:ReceiveMessage`, `sqs:DeleteMessage`, `sqs:ChangeMessageVisibility`, `sqs:GetQueueAttributes`, `sqs:GetQueueUrl` | the queue and its `-dlq` |

**The safeguard: a permissions boundary.** Creating users with policies is a privilege-escalation
path: an identity that can do it can make itself an admin. So per-service keys require a
permissions boundary, and every user ikit creates carries it:

- The boundary caps any ikit user at the S3 and SQS actions above, on resources named after the
  org's workloads (`arn:aws:s3:::<prefix>-*`, `arn:aws:sqs:<region>:<account>:<prefix>-*`, with
  `<prefix>` the org's workload prefix, e.g. `wl-regere`). Whatever ikit (or a bug, or a stolen
  provisioning key) puts in a user's policy, the user can't exceed it.
- The provisioning identity (the backend's profile) is allowed IAM actions only on
  `arn:aws:iam::<account>:user/ikit/<org>/*`, and `iam:CreateUser`, `iam:PutUserPolicy` and
  `iam:DeleteUserPolicy` only with the condition `iam:PermissionsBoundary` = the boundary's ARN.
  It is denied `iam:DeleteUserPermissionsBoundary` and `iam:PutUserPermissionsBoundary`.
- ikit doesn't create or change these two policies: `ikit res backend iam-policy <backend>` prints
  them for the account, region and prefix, to apply with Terraform/OpenTofu or the console.
  `ikit res backend test <backend>` checks the provisioning identity can do what it needs.

The provisioning identity needs: `iam:GetUser`, `iam:CreateUser`, `iam:TagUser`,
`iam:DeleteUser`, `iam:PutUserPolicy`, `iam:DeleteUserPolicy`, `iam:ListUserPolicies`,
`iam:CreateAccessKey`, `iam:DeleteAccessKey`, `iam:ListAccessKeys`, scoped as above, plus what
creating the resources needs (`s3:CreateBucket`, `s3:PutBucketTagging`, `s3:PutBucketVersioning`,
`s3:DeleteBucket`, `sqs:CreateQueue`, `sqs:TagQueue`, `sqs:SetQueueAttributes`,
`sqs:GetQueueAttributes`, `sqs:GetQueueUrl`, `sqs:DeleteQueue` on the same prefixes).

**Where the key lives.** The secret key goes to the org's secret store under
`org/<org>/workload/<wl>/identity/<service>`, as JSON by account, so it lands in
`secrets/org.age` for orgs that use one and teammates deploy with the same key. The state database
records the user and the key's ID, never the secret:

```text
service_identities  id, workload_id, service, account, profile, user_name, user_arn,
                    access_key_id, status ('pending' | 'ready'), orphaned,
                    created_at, rotated_at
```

**Lifecycle.**

| command | what happens to identities |
|---|---|
| `ikit plan` | `+ iam user wl-regere-dev-002-simulation-service (2 resources)` for a new one, `~ iam policy …` when the service's resources changed. |
| `ikit apply` | After creating resources: ensure the user (with the boundary), rewrite its policy, and create an access key if none is stored or the stored one is gone. New IAM keys take a few seconds to work everywhere, so apply waits until the key passes `sts:GetCallerIdentity` (up to a minute) before rendering. |
| `ikit svc rm` | Orphans the service's identity with its resources; its key keeps working until removed. |
| `ikit res rm` | Removing a service's last resource also deletes its keys and user (unless `--keep`). |
| `ikit wl rm --delete-resources` | Deletes the keys and users too. `--keep-resources` leaves them, listed for manual cleanup. |
| `ikit res rotate <service>` | Creates a second key (IAM allows two), stores it, redeploys, then deletes the old one. |
| `ikit res keys` | Lists the workload's identities: user, key ID, age, resources covered. |

**Teams and machines.** The first apply creates the key; later applies, by anyone with access to
the org's secrets, reuse it. If the secret is missing (e.g. a secret set again by hand), apply creates a new key and deletes the old, so a service never has more than two.
When a workload's users, policies and keys are in place, apply makes no IAM calls and rendering
reads regions from the resources (recorded when created) or the backend's settings, so deploying
needs no provisioning credentials; see [team.md](team.md).

**Changing a backend over.** Turning `--per-service-keys` on for a backend in use changes the
values of the services' key env vars; `plan` shows it as a change to the secrets file and the
next apply recreates their containers with their own keys. Turning it off goes back to the
backend's keys, leaving the users for `res rm`/`wl rm` to clean up.

**Not covered.** Roles instead of keys: targets here are laptops and non-AWS VMs, where an
instance role isn't available; IAM Roles Anywhere could replace keys later. Custom endpoints:
per-service keys are AWS IAM only; RustFS and MinIO users come with phase 2.

## Databases

`kind: database, api: postgres` replaces per-service database hooks like `create-platform-dbs`:

```yaml
needs:
  - { name: db, kind: database, api: postgres }
env:
  - { name: DATABASE_URL, from: "resource:db.url", secret: true }
```

With an in-workload backend bound to the workload's `postgres` service, the init step creates the
database and a role for the service. With `provider: aws` it creates a database inside an
existing RDS instance named by the backend (creating RDS instances themselves is out of scope).

## Phases

- **Phase 1, core model with AWS** (done). Registry `needs`, `from: resource:`, `use`, the tables,
  backends and bindings, `plan`/`apply`/`wl rm` handling, a new `ikit res` command
  (`list|show|adopt|rm|bind|backend`), S3 buckets (with versioning) and SQS queues (with DLQ)
  on AWS or a compatible server, tags, phase-1 credentials.
- **Phase 1.5, per-service credentials on AWS** (done). IAM users under `/ikit/<org>/` with a
  required permissions boundary, one inline policy per service, keys in the org's secret store,
  `res rotate`, `res keys`, `res backend set|iam-policy|test`.
- **Phase 2, self-hosted.** In-workload backends with init services: RustFS (or MinIO) for `s3`,
  ElasticMQ for `sqs`; `database`/`postgres` on the workload's postgres; retire
  `create-platform-dbs`.
- **Backend per need** (done, but for an `amqp` provider). `apis` lists, `when:` env entries,
  `--backend` on `sg add`/`svc add`, the console's Buckets and queues choices, and replacing a
  resource that exists (migration `0023`); see
  [Choosing a backend per need](#choosing-a-backend-per-need).
- **Phase 3, more providers and APIs.** Azure Blob and GCS, `amqp` on RabbitMQ, per-service
  credentials on self-hosted backends, drift for resource settings. (External S3/SQS-compatible
  servers already work.)

## Example: the simulation services in phase 1

```sh
ikit res backend add aws-s3  --api s3  --profile acme --region ap-south-1
ikit res backend add aws-sqs --api sqs --profile acme --region ap-south-1
ikit res backend bind dev aws-s3 aws-sqs

# Once per registry version: what the services need, and which env vars read it.
ikit registry version set simulation-service 0.0.0 \
  --need assets:s3 --need jobs:sqs:visibility_timeout=300,dead_letter=10 \
  --env-from STORAGE_BUCKET=resource:assets.name --env-from SQS_QUEUE_URL=resource:jobs.url \
  --env-from AWS_ACCESS_KEY_ID=resource:jobs.access_key_id \
  --env-from AWS_SECRET_ACCESS_KEY=resource:jobs.secret_access_key
ikit registry version set simulation-worker 0.0.0 \
  --need assets=simulation-service.assets --need jobs=simulation-service.jobs \
  --env-from STORAGE_BUCKET=resource:assets.name --env-from SQS_QUEUE_URL=resource:jobs.url

ikit sg add platform --services simulation-service,simulation-worker --wl wl-acme-dev-002
ikit plan
#  + bucket wl-acme-dev-002-simulation-service-assets-7f3k2a  (s3 via aws-s3, for simulation-service.assets)
#  + queue  wl-acme-dev-002-simulation-service-jobs  (sqs via aws-sqs, for simulation-service.jobs)
#  + simulation-service   ghcr.io/acme/simulation-service:latest
#  + simulation-worker    ghcr.io/acme/simulation-worker:latest
ikit apply
```

A queue created by hand before phase 1 is taken over with
`ikit res adopt simulation-service.jobs <queue url>`, and the existing
`acme-dev-simulation-b88b643e` bucket with `ikit res adopt simulation-service.assets
acme-dev-simulation-b88b643e`.

## Open questions

- ~~Should a binding be per env only, or also per target?~~ Decided: per need, chosen when the
  service is added, with the env's binding as the default. See
  [Choosing a backend per need](#choosing-a-backend-per-need).
- Resource `options` are per kind (visibility timeout, versioning, retention). Which belong in the
  registry spec and which can a workload override?
- Should `ikit destroy --purge` empty and delete buckets for throwaway dev workloads, or is
  `wl rm --delete-resources` enough?
- Per-service keys need IAM write access on the provisioning profile, contained by the path and
  boundary above. Should ikit also support handing out keys of IAM users made elsewhere (a
  `res keys import`), for accounts where nothing may create users?
- Should key rotation have a maximum age that `plan` warns about?
