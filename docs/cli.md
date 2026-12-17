# ikit command reference

Generated from the CLI definitions by `cargo test -p ikit-cli reference`; do not edit by hand. Regenerate with `UPDATE_CLI_REFERENCE=1 cargo test -p ikit-cli reference`.

Global options (any command): `--home`, `--org`, `--wl`, `-o/--output table|json`, `--no-input`, `--identity-file`, `--lock-timeout`, `-v`.

## `ikit init`

Create the ikit home and migrate every org's state database (safe to re-run)

## `ikit org`

Manage orgs: each has its own state database, registry, targets and workloads

### `ikit org create`

Create an org with its own state database, an empty registry and config

- `<NAME>`
- `--display-name`
- `--prefix` Workload name prefix (default: wl-<name>, giving <env>-wl-<name>-<nnnnn>)
- `--envs` Environments, comma-separated (default: dev,qa,stg,prod)
- `--color` The org's color, #rrggbb: the console's accent while it shows this org
- `--logo` The org's logo, an https:// image URL, shown by the console

### `ikit org set`

Change an org's display name, color, logo or backup storage (default: the active org).

e.g. `ikit org set --color '#22c55e'`, `ikit org set globex --color ""` (clears it), `ikit org set --backup-storage dr`.

- `<NAME>`
- `--display-name` Pass "" to clear
- `--color` #rrggbb, the console's accent for this org; pass "" to clear
- `--logo` https:// image URL shown by the console; pass "" to clear
- `--backup-storage` Storage for the org's disaster-recovery copy (`ikit org backup`), also the default for database backups. Best another bucket or account than the shared state. It must work without the org's secrets (as for `org remote set`). Pass "" to clear

### `ikit org list`

List orgs; * marks the active one

### `ikit org show`

Show an org (default: the active one)

- `<NAME>`

### `ikit org use`

Make an org active for later commands

- `<NAME>`

### `ikit org add-env`

Add an environment to the active org, so workloads can be created in it

- `<NAME>`

### `ikit org rm`

Delete an org's folder (database, registry, targets, profiles) and its keychain entries. Refused while it has workloads, unless --destroy takes them down first

- `<NAME>`
- `-y`, `--yes`
- `--destroy` First take every workload down: destroy its containers and volumes (all data), then remove it with the buckets, queues and IAM users ikit created for it
- `--empty-buckets` With --destroy: delete the files in those buckets first (permanently), so buckets that still hold files don't stop it

### `ikit org remote`

Keep the org's state in object storage, so a team shares one copy

#### `ikit org remote set`

Push the org to <storage prefix>/state/<org> in a storage, as generation 1. The storage's profile must not keep keys in the keychain (use `aws_profile`)

- `--storage` Storage to keep the state in (see `ikit storage list`)
- `--aws-profile` S3: named profile in ~/.aws/credentials, instead of the storage profile's
- `--region`

#### `ikit org remote show`

Show where the org's remote state lives

#### `ikit org remote rm`

Make the org local-only again; the remote state is left as it is

- `-y`, `--yes`

### `ikit org backup`

Disaster-recovery copies of the org's state in its backup storage (`ikit org set --backup-storage <name>`), apart from the shared state

#### `ikit org backup run`

Copy the org's state to its backup storage, as a new copy if it changed since the newest one. Every command that changes the org also does this

- `--storage` Storage to copy to (default: the org's backup storage)
- `--keep` Afterwards keep only the newest N copies (default: keep all)

#### `ikit org backup status`

Show the backup storage and the newest copy

#### `ikit org backup list`

List the copies, newest first

- `--limit`

#### `ikit org backup schedule`

Print a crontab line that makes a copy on a schedule

- `--cron` 5-field cron expression
- `--keep`

### `ikit org recover`

Create a local-only org from a disaster-recovery copy, e.g. s3://dr-bucket/ikit/dr/<org> (see `ikit org backup status`)

- `<URL>` s3://bucket/prefix, az://container/prefix, gs://bucket/prefix or local:/folder/prefix
- `--aws-profile` S3: named profile in ~/.aws/credentials (default: the environment)
- `--region` S3: region (default: the AWS profile's, else us-east-1)
- `--endpoint` S3-compatible endpoint, e.g. http://localhost:9000 for MinIO
- `--account` Azure: storage account
- `--credentials-file` GCS: service account key file
- `--copy` Recover this copy instead of the newest, e.g. the last one before a bad change (see --list)
- `--with-secrets` With --copy: also bring back that copy's secrets and who could read them. Off by default: an old copy may still let revoked keys in
- `--list` List the copies, newest first, and recover nothing

### `ikit org secrets`

Keep the org's secrets in an encrypted file that travels with its state, readable by the keys you grant

#### `ikit org secrets init`

Start the org's encrypted secrets file, secrets/org.age, readable by this machine's key (created if needed) and any --recipient, moving in what older versions kept in the keychain (deleted from it once read back). Any command that changes an org does this too; run it first to add --recipients such as a recovery key

- `--recipient` Another public key that can read the secrets, e.g. a recovery key (repeatable)

#### `ikit org secrets list`

Show who can read the org's secrets

#### `ikit org secrets grant`

Let a public key (age1… or ssh-ed25519 …) read the org's secrets

- `<KEY>`
- `--as` Whose key it is, e.g. alice@rg2k. Label a recovery key `recovery` and automation keys `ci-…` so `check` can tell them from people
- `--env` Grant only an environment's own secrets file (see `split`)

#### `ikit org secrets revoke`

Stop a key (or label) from reading the secrets. Rotate what it could read: it may have kept a copy

- `<KEY_OR_LABEL>`
- `--env` Revoke from an environment's own secrets file instead of the org's
- `-y`, `--yes`

#### `ikit org secrets split`

Give an environment its own secrets file for a smaller group: its workloads' and hooks' secrets move there, readable by your key and each --recipient

- `<ENV>`
- `--recipient`

#### `ikit org secrets merge`

Move an environment's secrets back into the org file; everyone who reads the org file can then read them

- `<ENV>`
- `-y`, `--yes`

#### `ikit org secrets check`

Fail if a secrets file has no recovery key or too few people to read it

- `--min-people` People (keys not labelled recovery… or ci…) each file needs

#### `ikit org secrets forget-keychain`

Delete keychain copies, left by older versions, of secrets the encrypted file holds

- `-y`, `--yes`

### `ikit org clone`

Create a local org from remote state, e.g. s3://bucket/ikit/state/<org>

- `<URL>` s3://bucket/prefix, az://container/prefix, gs://bucket/prefix or local:/folder/prefix
- `--aws-profile` S3: named profile in ~/.aws/credentials (default: the environment)
- `--region` S3: region (default: the AWS profile's, else us-east-1)
- `--endpoint` S3-compatible endpoint, e.g. http://localhost:9000 for MinIO
- `--account` Azure: storage account
- `--credentials-file` GCS: service account key file

### `ikit org pull`

Bring the local copy up to the remote's latest generation. Other commands do this themselves; use it to refresh or to drop local changes

- `--discard` Replace local changes that were never pushed

### `ikit org status`

Compare the local copy with the remote and show who holds the lock

### `ikit org history`

List the remote's generations, newest first

- `--limit`

### `ikit org restore`

Make an old generation current again, as a new generation; history is kept

- `<GENERATION>`
- `--with-secrets` Also bring back that generation's secrets and who could read them. Off by default: an old snapshot may still let revoked keys in
- `-y`, `--yes`

### `ikit org push`

Push local changes that a failed command left unpushed (see `ikit org status`)

### `ikit org unlock`

Remove the remote lock left by a crashed or offline writer

- `--force` Required: removes the lock whoever holds it
- `-y`, `--yes`

## `ikit identity`

This machine's key for reading orgs' encrypted secrets

### `ikit identity create`

Create this machine's key pair; the private key goes in ~/.config/ikit/identity.txt (readable by you only). Share the printed public key so a teammate can grant it an org's secrets

- `--replace` Replace the existing key. Orgs granted the old key must grant the new one
- `--print-only` Print a new key pair without storing it: for a recovery key kept offline, or a CI key (set its private key as IKIT_AGE_IDENTITY)
- `-y`, `--yes` Skip the confirmation prompt for --replace

### `ikit identity show`

Print this machine's public key

## `ikit profile`

Manage provider profiles (aws, azure, gcp, zerotier, k8s)

### `ikit profile add`

Add a profile. Missing fields are prompted for; secrets can also come from IKIT_SECRET_<FIELD> environment variables (e.g. IKIT_SECRET_API_TOKEN)

- `<KIND>` aws | azure | gcp | zerotier | k8s
- `<NAME>`
- `--set` Non-secret field value, e.g. --set region=eu-west-1 (repeatable)

### `ikit profile set`

Change fields of an existing profile. Secret fields are prompted for with --secret (or read from IKIT_SECRET_<FIELD>)

- `<KIND>`
- `<NAME>`
- `--set` Non-secret field value, e.g. --set region=eu-central-1 (repeatable)
- `--secret` Secret field to set (repeatable)
- `--unset` Field to remove (repeatable)

### `ikit profile list`

List profiles

- `--kind`

### `ikit profile show`

Show one profile. Secret values are never printed

- `<KIND>`
- `<NAME>`

### `ikit profile rm`

Remove a profile and its keychain secrets

- `<KIND>`
- `<NAME>`
- `-y`, `--yes` Skip the confirmation prompt

### `ikit profile fields`

List the fields a profile kind accepts

- `<KIND>`

## `ikit registry`

Manage the service registry: services, versions and images

### `ikit registry list`

List registry services

- `--category`
- `--tag`

### `ikit registry show`

Show a service and all its versions

- `<NAME>`

### `ikit registry add`

Add a service with its first version. For full specs, use `ikit registry import`

- `<NAME>`
- `--category`
- `--image` Image reference, e.g. ghcr.io/acme/orders-api:1.4.2
- `--port` Container port: PORT[:NAME][/udp] (repeatable)
- `--public-port` Container port browsers use (a UI, its API): `ikit open` publishes it and `service:<name>.public_url` points at it. PORT[:NAME] (repeatable)
- `--env` Env var: NAME (required) or NAME=DEFAULT (optional) (repeatable)
- `--secret-env` Required secret env var, stored in the keychain per workload (repeatable)
- `--volume` Volume: NAME:/container/path (repeatable)
- `--depends-on` Dependency: SERVICE[@CONSTRAINT], e.g. postgres@^16 (repeatable)
- `--need` Resource the service needs, created per workload: NAME:API[|API...][:OPTION,...] with APIs s3, sqs or amqp, e.g. jobs:sqs:visibility_timeout=300,dead_letter=10, jobs:sqs|amqp (the code speaks either; each workload service picks one) or assets:s3:versioning; or NAME=SERVICE.RESOURCE to share another service's (repeatable)
- `--env-from` Env var filled from a reference: NAME[@API]=resource:<name>.<field> (or service:…), e.g. SQS_QUEUE_URL=resource:jobs.url. With @API it is set only when the resource is on that API, e.g. AMQP_URL@amqp=resource:jobs.url (repeatable)
- `--command` Command that replaces the image's, split on whitespace, e.g. "python /app/worker.py". Arguments containing spaces need `registry import`. With `version set`, "" clears it
- `--replicas` Containers to run per instance (compose deploy.replicas), e.g. 3 workers on one queue
- `--display-name`
- `--description`
- `--tag` Tag for filtering (repeatable)
- `--owner`
- `--homepage`
- `--icon` Logo shown next to the service: an image URL (see `ikit registry search`)
- `--no-wire` Don't let ikit set the values it can supply itself (see `ikit registry wire`)
- `--no-image-ports` Don't read the ports the image declares when no --port is given
- `--no-image-volumes` Don't give it the volumes the image declares (or its built-in's) when no --volume is given. Without volumes a data service loses its data when its container is recreated
- `--keep` Leave this var asked when wiring (repeatable)

### `ikit registry set`

Change a service's details: description, tags, category, owner, homepage

- `<NAME>`
- `--display-name` Pass "" to clear
- `--description` Pass "" to clear
- `--owner` Pass "" to clear
- `--homepage` Pass "" to clear
- `--icon` Logo URL; pass "" to clear
- `--category`
- `--tag` Replace all tags (repeatable)
- `--add-tag`
- `--remove-tag`

### `ikit registry wire`

Let ikit set the values it can supply itself, so creating a workload asks only for what needs a person: a database URL gets the service its own database user (a generated password; the org gets the create-service-dbs script) and is built from the org's postgres; Redis/Valkey URLs are read from the key-value service; internal keys (`*_ENCRYPTION_KEY`, `JWT_SECRET`, ...) and data services' own passwords are generated; a frontend URL reads the public URL of the one service tagged `frontend`. Third-party passwords and keys (SMTP, API keys) stay asked. Changes every version in place

- `<NAMES>` Services to wire
- `--all` Every service in the registry
- `--keep` Leave this var asked: ikit doesn't generate or build it, now or when the service is wired again (kept in the registry) (repeatable)
- `--unkeep` Let ikit set a var `--keep` left alone again (repeatable)
- `--include` Also wire this optional var (no default) as if it were asked, e.g. an optional DATABASE_URL, which then gets the service its own database user (repeatable)
- `--dry-run` Only say what would change
- `-y`, `--yes` Skip the confirmation

### `ikit registry version`

Manage versions of a service

#### `ikit registry version set`

Change an existing version in place: image, digest, notes, or spec entries. Spec flags add or replace entries by key (env name, port, volume, dependency)

- `<NAME>`
- `--image`
- `--digest` Image digest, e.g. sha256:...; pass "" to clear
- `--notes` Release notes; pass "" to clear
- `--deprecate` Mark deprecated: hidden from `latest` and ranges, still usable when pinned
- `--undeprecate` Clear the deprecation
- `--port` Container port: PORT[:NAME][/udp] (repeatable)
- `--public-port` Container port browsers use (a UI, its API): `ikit open` publishes it and `service:<name>.public_url` points at it. PORT[:NAME] (repeatable)
- `--env` Env var: NAME (required) or NAME=DEFAULT (optional) (repeatable)
- `--secret-env` Required secret env var, stored in the keychain per workload (repeatable)
- `--volume` Volume: NAME:/container/path (repeatable)
- `--depends-on` Dependency: SERVICE[@CONSTRAINT], e.g. postgres@^16 (repeatable)
- `--need` Resource the service needs, created per workload: NAME:API[|API...][:OPTION,...] with APIs s3, sqs or amqp, e.g. jobs:sqs:visibility_timeout=300,dead_letter=10, jobs:sqs|amqp (the code speaks either; each workload service picks one) or assets:s3:versioning; or NAME=SERVICE.RESOURCE to share another service's (repeatable)
- `--env-from` Env var filled from a reference: NAME[@API]=resource:<name>.<field> (or service:…), e.g. SQS_QUEUE_URL=resource:jobs.url. With @API it is set only when the resource is on that API, e.g. AMQP_URL@amqp=resource:jobs.url (repeatable)
- `--command` Command that replaces the image's, split on whitespace, e.g. "python /app/worker.py". Arguments containing spaces need `registry import`. With `version set`, "" clears it
- `--replicas` Containers to run per instance (compose deploy.replicas), e.g. 3 workers on one queue
- `--remove-env`
- `--remove-port`
- `--remove-volume`
- `--remove-depends-on`
- `--remove-need`
- `--optional-env` Optional env var without a default: set per workload, or left out (repeatable)
- `--optional-secret-env` Optional secret env var: set per workload in the keychain, or left out (repeatable)
- `--env-description` An env var's description, shown where its value is set; "" clears it (repeatable)
- `--env-file` Declare the vars of a .env file: NAME=VALUE becomes optional with that default, NAME= optional without one. Names also given to --secret-env or --optional-secret-env are declared secret and their value in the file is ignored: set it per workload (`ikit svc set --env-file`)
- `--onward` Make the env var changes to this version and every later one, so they aren't lost on the next upgrade. Only env var changes can go with it
- `-y`, `--yes` Skip the confirmation when workloads use this version

#### `ikit registry version add`

Add a version. Without spec flags, the spec is copied from --from or the newest version

- `<NAME>`
- `--image`
- `--digest`
- `--notes`
- `--from` Version to copy the spec from
- `--port` Container port: PORT[:NAME][/udp] (repeatable)
- `--public-port` Container port browsers use (a UI, its API): `ikit open` publishes it and `service:<name>.public_url` points at it. PORT[:NAME] (repeatable)
- `--env` Env var: NAME (required) or NAME=DEFAULT (optional) (repeatable)
- `--secret-env` Required secret env var, stored in the keychain per workload (repeatable)
- `--volume` Volume: NAME:/container/path (repeatable)
- `--depends-on` Dependency: SERVICE[@CONSTRAINT], e.g. postgres@^16 (repeatable)
- `--need` Resource the service needs, created per workload: NAME:API[|API...][:OPTION,...] with APIs s3, sqs or amqp, e.g. jobs:sqs:visibility_timeout=300,dead_letter=10, jobs:sqs|amqp (the code speaks either; each workload service picks one) or assets:s3:versioning; or NAME=SERVICE.RESOURCE to share another service's (repeatable)
- `--env-from` Env var filled from a reference: NAME[@API]=resource:<name>.<field> (or service:…), e.g. SQS_QUEUE_URL=resource:jobs.url. With @API it is set only when the resource is on that API, e.g. AMQP_URL@amqp=resource:jobs.url (repeatable)
- `--command` Command that replaces the image's, split on whitespace, e.g. "python /app/worker.py". Arguments containing spaces need `registry import`. With `version set`, "" clears it
- `--replicas` Containers to run per instance (compose deploy.replicas), e.g. 3 workers on one queue

#### `ikit registry version pin`

Pin a version to its image's current digest (docker buildx imagetools), so deploys use `image@sha256:…`. Required for envs in the org's `require_digest_envs`. A service has one pinned version: the service's other versions are unpinned

- `<NAME>`

#### `ikit registry version deprecate`

Mark a version deprecated: hidden from `latest` and ranges, still usable when pinned

- `<NAME>`
- `--undo` Clear the deprecation instead

#### `ikit registry version rm`

Remove a version (refused while workloads use it)

- `<NAME>`
- `-y`, `--yes`

#### `ikit registry version prune`

Remove all but the newest N versions of a service, skipping versions any workload runs (so a rollback target stays as long as something uses it). For services that get a version per release from `ikit svc deploy`

- `<NAME>`
- `--keep` How many of the newest versions to keep
- `--dry-run` Only list what would be removed
- `-y`, `--yes`

### `ikit registry rm`

Remove a service and all its versions (refused while workloads use it)

- `<NAME>`
- `-y`, `--yes`

### `ikit registry builtin`

Ready-made services with full specs (postgres, valkey). A new org's registry starts empty; add the ones you want

#### `ikit registry builtin list`

List them, and whether each is in the registry already

#### `ikit registry builtin add`

Add them to the registry with their healthchecks, volumes and env, e.g. `ikit registry builtin add postgres valkey`. Ones already there are left as they are

- `<NAMES>`

### `ikit registry import`

Import services from a registry.yaml file

- `<FILE>`
- `--replace` Also delete services and versions missing from the file (in-use entries are kept)

### `ikit registry export`

Write the registry as YAML (to stdout, or --file)

- `-f`, `--file`

### `ikit registry env-history`

What changed in a service's env: its versions' declarations (the image) and the values environments set, newest first, with who and when. Secrets by name only

- `<NAME>`
- `--var` Only this var's changes
- `--image-only` Only the image's changes, no environment's
- `--limit` At most this many

### `ikit registry env-compare`

A service's env side by side in every environment running it: each var's value (set there, or the image's default) per environment, the ones that differ marked. Secrets show only whether they are set

- `<NAME>`
- `--differences` Only the vars whose values differ

### `ikit registry usage`

Show which workload services use a registry service

- `<NAME>` Leave out to list what uses every service

### `ikit registry outdated`

Workload services on older or deprecated versions (run `registry sync` first to learn about new upstream tags). Exits 2 when any are found

- `--current` Only the selected workload (--wl or the active one) instead of the whole org

### `ikit registry search`

Search the public image catalog (Docker Hub) for images to add, with their logos. Without a query, lists the official images of --category (or all of them).

e.g. `ikit registry search postgres`, `ikit registry search --category data`.

- `<QUERY>`
- `--category` Only images that fit this category: app, platform or data
- `--limit` How many to show

### `ikit registry tags`

List an image's version tags, newest first: from Docker Hub, GHCR or any registry (private ones with `ikit registry login`). e.g. `ikit registry tags postgres`

- `<IMAGE>` Image without a tag, e.g. postgres or ghcr.io/acme/orders-api
- `--pre` Include prerelease tags (e.g. 2.0.0-rc.1)
- `--limit` Only the newest N (default: all)

### `ikit registry icons`

Fill in the icon of every service that has none, from the catalog logo of its image (Docker Hub images only)

### `ikit registry sync`

Find image tags newer than a service's newest version (and add them with --add)

- `<NAME>`
- `--add` Add the new versions, copying the newest version's spec
- `--pre` Include prerelease tags (e.g. 2.0.0-rc.1)

### `ikit registry login`

Store credentials for a private image registry; `ikit apply` logs the target in before pulling. The password or token is read from a prompt or IKIT_REGISTRY_PASSWORD

- `<HOST>` Registry host, e.g. ghcr.io or 123456789012.dkr.ecr.eu-west-1.amazonaws.com
- `-u`, `--username`

### `ikit registry logins`

List stored registry logins

### `ikit registry ghcr`

List the container packages on GHCR that the ghcr.io login can see, private ones included: its user's, those of every owner of a GHCR image in the registry, and those of the owners added with `ghcr add-owner`. Needs a classic token with read:packages (`ikit registry login ghcr.io`)

#### `ikit registry ghcr owners`

List the added owners

#### `ikit registry ghcr add-owner`

Also list a GitHub user's or org's packages, with the org's one ghcr.io login (its private ones show when the token can see them)

- `<OWNER>`

#### `ikit registry ghcr rm-owner`

Stop listing an added owner's packages

- `<OWNER>`

### `ikit registry logout`

Remove a registry login and its stored password

- `<HOST>`

## `ikit target`

Manage targets: the VMs and Kubernetes clusters workloads run on

### `ikit target attach`

Register an existing VM or cluster, then test it

#### `ikit target attach vm`

A VM running Docker: this machine (--local), one reached over SSH, or one reached over SSH at its ZeroTier address (--zt with --node)

- `<NAME>`
- `--local` This machine
- `--ssh` [user@]host[:port]; uses your ssh config and agent
- `--zt` ikit ZeroTier network the VM is on; it is reached at its address there
- `--node` The VM's ZeroTier node ID (`zerotier-cli info` on the VM); it is authorized, even before it joins
- `--user` SSH user, with --zt
- `--port` SSH port, with --zt
- `--identity` SSH private key
- `--no-test` Skip the connectivity test

#### `ikit target attach k8s`

A Kubernetes cluster from a kubeconfig context

- `<NAME>`
- `--context`
- `--kubeconfig` kubeconfig path (default: $KUBECONFIG or ~/.kube/config)
- `--no-test`

### `ikit target list`

List targets

### `ikit target show`

Show a target and its last test results

- `<NAME>`

### `ikit target test`

Check a target is reachable and ready for workloads

- `<NAME>`
- `--host` Check only what setting the host up needs (SSH, the OS, apt, root or passwordless sudo), with nothing installed on it; the target's status is left as it was

### `ikit target ports`

Show the host ports in use or claimed on a VM target, who holds each, and what is still free in `ports.range`

- `<NAME>`
- `--reserve` Keep ikit off this host port (something outside ikit needs it), in the org's config.yaml `ports.reserved`
- `--unreserve` Let ikit hand this host port out again

### `ikit target use-zt`

Reach an SSH target over ZeroTier from now on: join it to the network over its current connection, authorize it, and switch to its ZeroTier address

- `<NAME>`
- `<NETWORK>` ikit network name (see `ikit net zt list`)
- `--no-test`

### `ikit target edge`

Manage the reverse proxy (Caddy or Ferron) on a VM target's host

#### `ikit target edge install`

Set up a reverse proxy on the target's host for this org: install it, adopt one that is already installed, or join the one another org runs there. Ports 80/443 go to it, and routes (`ikit route add`) get certificates automatically

- `<TARGET>`
- `<KIND>` caddy or ferron (default: the one already on the host, else asked)
- `--email` ACME account email for this org's certificates, saved as `edge.acme_email` in the org's config.yaml (default: the one already there)
- `--staging` Use Let's Encrypt staging (untrusted certificates, for trying things out)
- `--exclusive` Keep other orgs off this proxy
- `--open-firewall` Allow ports 80 and 443 in ufw or firewalld
- `-y`, `--yes`

#### `ikit target edge status`

Show the proxy, the orgs using it and the sites it serves

- `<TARGET>`

#### `ikit target edge upgrade`

Upgrade the proxy's package (every org on the host is affected). The previous version is reinstalled if the new one rejects the config or does not start

- `<TARGET>`
- `-y`, `--yes`

#### `ikit target edge reload`

Check the proxy's config and reload it

- `<TARGET>`

#### `ikit target edge uninstall`

Take this org off the proxy. The last org removes ikit from it: a proxy ikit installed is stopped, an adopted one keeps running without ikit's sites

- `<TARGET>`
- `--purge` Also remove the package (not for adopted proxies)
- `-y`, `--yes`

### `ikit target roles`

The host roles built into ikit (Docker, ufw, fail2ban, tools); with a target, which ones the org picked for it, the values they ran with and what the host has now

- `<NAME>` Without one, lists the roles
- `--no-check` Don't ask the host; show only what the org's state says

### `ikit target prepare`

Set up a VM target's host with the roles you pick: each runs as root over SSH, in the catalog's order (ufw last), skipping the ones the host already has. Asks which roles when --roles is left out

- `<NAME>`
- `--roles` Comma-separated, e.g. docker,fail2ban,ufw (see `ikit target roles`)
- `--param` A role's value: `<role>.<PARAM>=<value>`, e.g. docker.LOG_MAX_SIZE=100m (repeatable). A role given none runs with the ones saved from its last run
- `--force` Run roles the host already has again (e.g. to apply new values)
- `--remove` Take the roles off the host instead (only those that can come off)
- `--dry-run` Check the host and show what would run; change nothing
- `--this-machine` Allow a target that is this machine
- `-y`, `--yes`

### `ikit target role-history`

Runs of host roles, newest first

- `<NAME>` Only this target
- `--role`
- `--limit`

### `ikit target detach`

Remove an attached target from ikit (the host or cluster is not touched)

- `<NAME>`
- `-y`, `--yes`

## `ikit wl`

Manage workloads (named <env>-<prefix>-<nnnnn>, e.g. dev-wl-acme-00001, unless given a name)

### `ikit wl create`

Create a workload on a target and select it

- `--env` Environment from config.yaml (dev, qa, stg, prod by default)
- `--target` Target to run on (see `ikit target list`)
- `--name` Its name, with any of {org}, {prefix}, {env}, {target} and {nnnnn} (the env's next number, 00001…), e.g. `api-{env}` [default: {env}-{prefix}-{nnnnn}]

### `ikit wl list`

List workloads; * marks the selected one

- `--env`
- `--all-orgs` List workloads of every org

### `ikit wl show`

Show a workload and its services (default: the selected one)

- `<NAME>`

### `ikit wl runs`

Show the workload's apply and destroy history

- `<NAME>`
- `--limit`

### `ikit wl use`

Select the workload later commands act on; switches to its org if needed

- `<NAME>`

### `ikit wl rm`

Remove a workload definition and its keychain secrets. Only for a workload with nothing deployed (never applied, or destroyed): run `ikit destroy` first. Containers are never torn down by this command

- `<NAME>`
- `-y`, `--yes`
- `--delete-resources` Also delete the buckets and queues ikit created for it (a bucket must be empty)
- `--keep-resources` Leave the buckets and queues ikit created where they are, and forget them
- `--empty-buckets` With --delete-resources: delete the files in its buckets first (permanently)

### `ikit wl link`

Let the selected workload (or --wl) reach another workload's app and platform services, e.g. an app workload its platform workload. Both must be on one target

- `<PROVIDER>` The workload to reach

### `ikit wl unlink`

Remove a link made with `wl link`

- `<PROVIDER>`

### `ikit wl links`

Show which workloads the selected one links to, and which link to it

- `<NAME>`

### `ikit wl promote`

Promote: move the selected workload's services (or --wl's) to the versions `--from` runs, e.g. uat to what dev runs now, each pinned to that version. Values stay: each environment keeps its own. Deploy afterwards with `ikit apply`

- `--from` The workload whose versions to take
- `--dry-run` Show what would change, and stop

### `ikit wl save-stack`

Save the selected workload as a stack: a folder `ikit up` deploys again, anywhere, on the same versions. Every service is pinned (`core@1.4.2`); the folder holds the recipe, those registry versions and the scripts its hooks run. Required secrets become questions; optional values stay with each environment

- `<NAME>` The stack's name (a slug, e.g. orders-1-4)
- `--dir` Folder to write [default: the org's stacks, so `ikit up <name>` finds it and teammates get it with the org]
- `--description`
- `--with-links` Also the workloads it links to (e.g. its platform workload), deployed first
- `--replace` Replace a stack already in the folder
- `--dry-run` Show the stack without writing it
- `--pin-digests` Pin versions on a moving image tag (`:latest`) to the image's current digest first, so the stack deploys exactly that image (`registry version pin`)
- `--ask-prompt` Ask a question with this prompt instead: `NAME=TEXT`, NAME as in the recipe's asks (repeatable)
- `--ask-scope` Ask a question once for every env of the org (`NAME=org`) or per env (`NAME=env`) (repeatable)

## `ikit sg`

Manage a workload's service groups (app, platform, data)

### `ikit sg add`

Add services from the registry to a group (created if needed). Without --services, pick them interactively

- `<KIND>`
- `--services` SERVICE[@CONSTRAINT] list, e.g. postgres@16,redis. Constraints: latest, 1.4.2, 16, ^1.4
- `--with-deps` Add missing dependencies without asking
- `--all-categories` Offer services from every category, not just this group's
- `--set` Env value: SERVICE.KEY=VALUE (repeatable). Secrets come from prompts or IKIT_SECRET_<SERVICE>_<KEY>
- `--backend` Backend for one of a service's own buckets or queues: SERVICE.NEED=BACKEND (repeatable), SERVICE being the instance name, e.g. sim.jobs=rabbitmq. It must speak one of the APIs the need lists. Others go on the env's binding; interactively, a need with several candidate backends is asked about

### `ikit sg list`

List groups and their services

### `ikit sg rm`

Remove a group with all its services

- `<KIND>`
- `-y`, `--yes`

## `ikit render`

Show the compose file the selected workload deploys (secret values are not shown)

## `ikit plan`

Show what `apply` would change on the workload's target

## `ikit apply`

Deploy the selected workload to its target with Docker Compose

- `-y`, `--yes` Skip the confirmation prompt
- `--allow-changed` Re-run hook scripts that changed after they were applied
- `--force` Apply even when the plan has no changes (recreates drifted containers)
- `--pull` Pull images first, so floating tags such as `:latest` pick up new pushes; only containers whose image changed are recreated. Without services, pulls all of them. Refused in envs that require digest-pinned images (use `ikit svc deploy`)

## `ikit status`

Show the workload's containers on its target

- `--drift` Compare running containers with the applied files; exits 2 when they differ
- `--all` With --drift: every applied workload in the org

## `ikit logs`

Show the logs of the workload's containers on its target (locally or over SSH)

- `<SERVICES>` Services to show (default: all of them)
- `-f`, `--follow` Keep streaming new lines
- `-n`, `--tail` Lines to show from the end of each log (default: all)
- `--since` Only lines newer than this, e.g. 10m, 2h or 2026-11-28T10:00:00
- `-t`, `--timestamps` Prefix each line with its timestamp

## `ikit restart`

Restart the workload's containers on its target (all of them, or these services), without recreating them: the same image, env and volumes. For a stuck service; `apply --force` recreates instead

- `<SERVICES>` Services to restart (default: all of them)

## `ikit destroy`

Stop and remove the workload's containers; the definition is kept

- `--volumes` Also delete its volumes (all data)
- `-y`, `--yes`

## `ikit storage`

Manage blob storage (S3/MinIO, Azure, GCS, local) for backups

### `ikit storage add`

Add a blob storage location (for backups)

- `<NAME>`
- `--provider`
- `--bucket` Bucket (S3, GCS) or container (Azure); any label for local storage
- `--prefix` Key prefix inside the bucket
- `--profile` Profile with credentials: aws for S3, azure, gcp. Omit to use the environment
- `--endpoint` S3-compatible endpoint, e.g. http://localhost:9000 for MinIO
- `--region`
- `--account` Azure storage account
- `--root` Local: folder to store into

### `ikit storage list`

List blob storage locations

### `ikit storage show`

Show a storage location: provider, bucket, prefix and profile

- `<NAME>`

### `ikit storage test`

Write, read back and delete a probe object

- `<NAME>`

### `ikit storage objects`

List objects under the storage's prefix

- `<NAME>`
- `<PREFIX>`

### `ikit storage rm`

Remove a storage from ikit (refused while backups are catalogued in it, or it holds the org's shared state or is its backup storage)

- `<NAME>`
- `-y`, `--yes`

## `ikit stack`

The stacks saved in the org: workloads written down to launch again (`ikit up <name>`)

### `ikit stack list`

List the stacks saved in the org (`ikit wl save-stack`). Launch one with `ikit up <name>`

### `ikit stack import`

Copy a stack folder (saved with `--dir`, or before stacks lived in the org) into the org's stacks, under its recipe's name

- `<DIR>`
- `--replace` Replace a stack of that name the org already has

### `ikit stack rm`

Delete a stack saved in the org. Workloads launched from it are not touched

- `<NAME>`
- `-y`, `--yes`

## `ikit backup`

Back up and restore database services

### `ikit backup run`

Dump each database of a database service of the workload to storage

- `<SERVICE>`
- `--storage` Storage to write to (default: the org's backup storage, else the only one)
- `--keep` Afterwards keep only the newest N backups of each of its databases

### `ikit backup list`

List backups (of the selected workload, or --all)

- `--service`
- `--all` Backups of every workload in the org

### `ikit backup restore`

Restore a backup into its database, replacing the data there

- `<ID>`
- `-y`, `--yes`

### `ikit backup prune`

Delete all but the newest N backups of each database of a service

- `<SERVICE>`
- `--keep`
- `-y`, `--yes`

### `ikit backup schedule`

Print a crontab line that runs this backup on a schedule

- `<SERVICE>`
- `--cron` 5-field cron expression
- `--storage`
- `--keep`

## `ikit hook`

Manage hooks: SQL scripts, shell commands, HTTP calls, MCP tools and library scripts run around the workload's deploys

### `ikit hook add`

Add a hook. Exactly one of --source (SQL scripts), --shell, --http, --mcp or --script picks the kind.

SQL scripts run once each (tracked in the database's `_ikit_hook_ledger`); `R__*.sql` scripts re-run when they change. Shell, HTTP and MCP hooks run every time their phase comes.

- `<NAME>`
- `--source` SQL: a .sql file, or a folder whose *.sql files run in name order
- `--store` SQL: keep the files' contents in the hook, synced and backed up with the org, instead of reading --source on every apply. Change them with `ikit hook files`
- `--shell` Shell: a command run with `sh -c`, in --service's container or on the target host. $IKIT_ORG, $IKIT_WORKLOAD, $IKIT_ENV, $IKIT_TARGET, $IKIT_PHASE, $IKIT_RUN_ID are set
- `--http` HTTP: `METHOD URL`, e.g. "POST https://hooks.slack.com/services/...". The URL is kept in the keychain
- `--mcp` MCP: the command that starts an MCP server over stdio, split on spaces, e.g. "npx -y @acme/mcp-server". Runs on this machine; needs --tool
- `--script` Script: a script from the org's library (`ikit script add`), run with its params resolved against this workload
- `--param` Script: override or add a param, `NAME=value` or `NAME=@source` (repeatable)
- `--tool` MCP: the tool to call
- `--args` MCP: tool arguments as a JSON object; {{workload}} and friends are replaced in string values
- `--secret-env` MCP: env var the server needs, kept in the keychain (repeatable). Its value is read from the same variable in this shell, or prompted for
- `--service` Service the hook runs in (required for SQL)
- `--phase` When it runs. SQL hooks run post-data (after the data services are up, before the apps start: like docker-entrypoint-initdb.d) or post-apply
- `--via` SQL: `exec` (through the container, no ports needed) or `direct` (to the service's published port)
- `--engine` SQL: postgres or mysql (detected from the service when omitted)
- `--database` SQL: database to run in (default: the one the service's env configures)
- `--body` HTTP: request body; {{org}}, {{workload}}, {{env}}, {{target}}, {{phase}} and {{run_id}} are replaced
- `--header` HTTP: header `Name: value` (repeatable)
- `--warn-only` Report failures as warnings instead of failing the run (the default for HTTP)
- `--fail-on-error` Fail the run when this hook fails (the default for SQL and shell)

### `ikit hook list`

List the workload's hooks

### `ikit hook rm`

Remove a hook (a SQL hook's ledger rows stay in the database)

- `<NAME>`
- `-y`, `--yes`

### `ikit hook files`

List, add or remove the SQL files a hook keeps (`hook add --store`). A file that already ran isn't run again; an edited one is refused, except `R__*.sql`, which re-runs

- `<NAME>`
- `--add` A .sql file, or a folder of them, to add; one of the same name is replaced (repeatable)
- `--rm` A file to remove, by name (repeatable). It is not undone in the database

### `ikit hook run`

Run post-apply hooks now (or just one hook) against the deployed workload, without re-deploying

- `<NAME>` Only this hook
- `--allow-changed` Also re-run SQL scripts that changed after they were applied

### `ikit hook history`

Show hook steps that ran (or failed), newest first

- `<NAME>`
- `--limit`

## `ikit script`

The org's script library: scripts run against workloads with their env (credentials, hosts, containers) resolved from ikit's state

### `ikit script add`

Add a script to the org's library, or update it from its file.

The file's `# ikit:` header names it, says where it runs and maps the env vars it reads to sources in ikit's state (see docs/scripts.md). Flags fill in or override the header.

- `<FILE>`
- `--name`
- `--runs-on` target (the workload's host, in its compose folder), local (this machine) or service:<name> (inside that service's container)
- `--interpreter` sh, bash, python3 or sql (default: sql for .sql files, else from the #! line)
- `--description`
- `--param` An env var the script reads: `NAME=value`, or `NAME=@source` to resolve it, e.g. `PGPASS=@service.postgres.env.POSTGRES_PASSWORD` (repeatable)
- `-y`, `--yes` Let ikit set the env vars the script sets itself (e.g. `DATABASE_URL=`) without asking: the file gets them as header params

### `ikit script list`

List the org's scripts

### `ikit script show`

Show a script's params, input and where it runs

- `<NAME>`
- `--body` Also print the script itself

### `ikit script export`

Print a script exactly as it was added (or an earlier version of it)

- `<NAME>`

### `ikit script versions`

List a script's saved versions, newest first: each body it was added with, and who added it. `export --version` prints one; adding that file again restores it

- `<NAME>`
- `--limit`

### `ikit script rm`

Remove a script and its history (refused while a hook runs it)

- `<NAME>`
- `-y`, `--yes`

### `ikit script run`

Run a script against the selected workload (or --to), after showing what it will run with

- `<NAME>`
- `--to` The workload it runs against (default: --wl or the selected one)
- `--from` A second workload whose values `from.` params read (e.g. prod, when copying a dump into dev)
- `--param` Override or add a param: `NAME=value` or `NAME=@source` (repeatable)
- `--csv` Use this CSV file instead of the rows built from the services
- `--database` SQL scripts: the database to run in (default: the script's, else the service's)
- `--timeout` Seconds before the script is stopped (default: its header's, or 600)
- `--dry-run` Only show what it would run with, whether its `check:` says it's already done, and what it would do (scripts that honour IKIT_DRY_RUN=1)
- `--force` Run even when its `check:` says it's done, or it isn't safe to run twice and already succeeded on the workload
- `-y`, `--yes`
- `<ARGS>` Arguments passed to the script, after `--`

### `ikit script history`

Show script runs, newest first (of every workload, or --wl's)

- `<NAME>`
- `--limit`

## `ikit cred`

Every credential the org keeps (service secrets, registry logins, provider profiles, MCP tokens): where each is used, and rotation. Values are never shown

### `ikit cred list`

List every credential the org keeps (service secrets, registry logins, provider profiles, MCP tokens) with where each is used. Values are never shown

- `--kind` Only these kinds: service-secret, registry-login, profile or mcp-token

### `ikit cred where`

Show one credential and what reads it

- `<ID>`

### `ikit cred rotate`

Give a credential a new value: generated (`--generate`, for secrets ikit generates) or read from a prompt or IKIT_SECRET_VALUE. Names the workloads to redeploy; nothing is redeployed by itself

- `<ID>`
- `--generate`

## `ikit mcp`

Serve ikit tools to AI agents over MCP (stdio or HTTP)

### `ikit mcp serve`

Serve the org's tools over stdio (the default, for local MCP clients such as Claude Code) or streamable HTTP for remote agents

- `--stdio` Serve over stdin/stdout (the default)
- `--http` Serve over HTTP at http://ADDR/mcp, with bearer tokens from `ikit mcp token create`. ADDR is HOST:PORT where HOST is localhost, a loopback or ZeroTier address of this machine, `zt` (the first joined ZeroTier network), a ZeroTier network ID or interface name. Other interfaces are refused
- `--workload` Only reach these workloads (repeat or comma-separate); other workloads look missing and tools for the whole org are refused. Over HTTP, tokens can narrow it further

### `ikit mcp token`

Manage the bearer tokens `ikit mcp serve --http` accepts

#### `ikit mcp token create`

Create a token; it is printed once and only its hash is kept

- `<NAME>` A name for who uses it, e.g. the agent or machine
- `--workload` Only reach these workloads (repeat or comma-separate); default: the whole org

#### `ikit mcp token list`

#### `ikit mcp token rm`

Revoke a token; a running server rejects it from the next request

- `<NAME>`

### `ikit mcp install`

Register `ikit mcp serve` for the active org (or --org) with an MCP client

- `<CLIENT>`
- `--scope` Claude Code config scope
- `--dry-run` Print the command instead of running it
- `--workload` Register a server that only reaches these workloads (see `mcp serve --workload`)

## `ikit net`

Manage networks: ZeroTier networks, members and links to workloads

### `ikit net zt`

ZeroTier networks: create, join, authorize members, link to workloads

#### `ikit net zt create`

Create a private network in ZeroTier Central (needs a zerotier profile)

- `<NAME>`
- `--profile` zerotier profile with the Central API token
- `--cidr` Managed route and address pool (default: a free 10.147.x.0/24)
- `--link` Link a workload to it (default: the selected workload, if any; --no-link to skip)
- `--no-link` Do not link the selected workload

#### `ikit net zt attach`

Register an existing network by its ID

- `<NAME>`
- `<NETWORK_ID>` 16-digit network ID
- `--profile`
- `--link` Link a workload to it

#### `ikit net zt list`

#### `ikit net zt show`

Show a network's Central config and members

- `<NAME>`

#### `ikit net zt members`

List a network's members

- `<NAME>`

#### `ikit net zt join`

Join this machine (or --target) to the network

- `<NAME>`
- `--target` VM target to join instead of this machine (over SSH)
- `--authorize` Also authorize the node in Central
- `--member-name` Member name in Central (default: the target's name)

#### `ikit net zt leave`

Leave the network on this machine (or --target)

- `<NAME>`
- `--target`
- `--deauthorize` Also deauthorize the node in Central

#### `ikit net zt authorize`

Authorize a node (10-digit ID from `zerotier-cli info`); works before it joins

- `<NAME>`
- `<NODE>`
- `--member-name` Member name in Central

#### `ikit net zt deauthorize`

Revoke a node's access

- `<NAME>`
- `<NODE>`

#### `ikit net zt link`

Link the selected workload (or --wl) to the network

- `<NAME>`
- `--sidecar` Also run a ZeroTier sidecar container in the workload that joins the network, for VM targets without ZeroTier installed. Applied on the next `ikit apply`

#### `ikit net zt sidecar`

Turn the ZeroTier sidecar of the selected workload (or --wl) on or off

- `<STATE>`

#### `ikit net zt unlink`

Unlink the selected workload (or --wl) from its network

#### `ikit net zt status`

Show this machine's (or --target's) ZeroTier node and joined networks

- `--target`

#### `ikit net zt rm`

Remove a network from ikit (refused while workloads are linked)

- `<NAME>`
- `--delete` Also delete it in ZeroTier Central (networks ikit created only)
- `-y`, `--yes`

### `ikit net docker`

Docker networks outside the selected workload (or --wl) that a group joins

#### `ikit net docker attach`

Have a group join an existing Docker network (`external: true`) from the next apply. Its services also get a `<workload>-<service>` alias there

- `<NAME>`
- `--group` The service group that joins it

#### `ikit net docker detach`

Stop a group (or, without --group, every group) joining a Docker network

- `<NAME>`
- `--group`

#### `ikit net docker list`

## `ikit route`

Route domains to the workload's services through the target's reverse proxy

### `ikit route status`

Each domain's health: whether its DNS points at the target and HTTPS answers

### `ikit route add`

Route a domain (and optional path prefix) through the target's reverse proxy, with a certificate from ACME, to a service (its port is published on the host's loopback address only), to a folder of static files the proxy serves itself (`--static`), or to an address such as a process on the host (`--to`). Takes effect on the next apply

- `<SERVICE>` Service instance (default: asked, unless --static or --to is given)
- `--host` Domain (default: the org's host template under `edge.base_domain`)
- `--path` Path prefix, stripped before proxying, e.g. /api
- `--port` Container port number or registry port name (default: `http`, else the first)
- `--tls` acme (public certificate), internal (the proxy's own CA) or off (plain HTTP)
- `--static` Serve the files of this local folder (e.g. a build's dist/). Each apply copies changed files to the host. Needs --host
- `--spa` With --static: answer requests for missing files with index.html (single-page apps)
- `--to` Proxy to an address instead of a service: a port on the host (3000), host:port or http(s)://host:port. Needs --host
- `--keep-prefix` With --path: pass the prefix on instead of stripping it, for apps served under a base path (e.g. a Next.js basePath of /ui/app1). Caddy only

### `ikit route snippet`

Add extra proxy directives to a route (`host` or `host/path`), written into its Caddyfile or ferron.conf block as they are: headers, auth, rate limits, timeouts. The proxy checks them on apply and keeps the previous site if they are invalid

- `<ROUTE>`
- `--file` File with the directives (`-` reads stdin)
- `--clear` Remove the route's snippet
- `--show` Print the route's snippet

### `ikit route list`

List the workload's routes and redirects

### `ikit route rm`

Remove a route: `host` or `host/path`

- `<ROUTE>`

### `ikit route redirect`

Redirect a domain to a URL, keeping the request path (e.g. www → apex)

- `<HOST>`
- `<TO>` e.g. https://acme.com
- `--temporary` 302/307 instead of a permanent redirect
- `--tls`

### `ikit route unredirect`

Remove a redirect

- `<HOST>`

### `ikit route auto`

Keep routes in step with the workload's services, at the org's host template

#### `ikit route auto on`

Route every service in these groups that has a port named --port-name

- `--groups`
- `--port-name`

#### `ikit route auto off`

Stop and remove automatic routes (manual routes stay)

## `ikit res`

Buckets and queues services need, and the backends (AWS, or S3/SQS-compatible servers) that provide them

### `ikit res list`

List the workload's resources (or, with --all, every workload's)

- `--all`

### `ikit res show`

Show one resource: <service>.<resource>

- `<RESOURCE>`

### `ikit res bind`

Put a resource on this backend instead of the one bound to the workload's env; the backend must speak one of the APIs the service's need lists. Before it exists it just moves. Once it exists it is replaced: the next `ikit apply` creates a new one there and leaves the old one (nothing is copied) for `ikit res rm <resource> --replaced`

- `<RESOURCE>`
- `<BACKEND>`
- `-y`, `--yes`

### `ikit res adopt`

Use an existing bucket or queue for the resource instead of creating one. ikit never deletes adopted resources, only forgets them

- `<RESOURCE>`
- `<ID>` Bucket name, or queue name or URL

### `ikit res rm`

Remove a resource no service needs any more (after `ikit svc rm`). One ikit created is deleted at its backend; a bucket must be empty

- `<RESOURCE>`
- `--keep` Forget it but leave it at the backend
- `--replaced` Remove the ones it replaced when it was put on another backend, not it
- `-y`, `--yes`

### `ikit res backend`

Backends that provide resources, and which one each env uses

#### `ikit res backend add`

Add a backend: AWS itself, or an S3- or SQS-compatible server with --endpoint

- `<NAME>`
- `--api` s3 (buckets) or sqs (queues)
- `--provider`
- `--profile` aws profile with credentials; services get them too. Omit to use the environment
- `--region` Default: the profile's region, else us-east-1
- `--endpoint` A compatible server, e.g. http://minio.lan:9000. Must be reachable from targets
- `--per-service-keys` Give each service an IAM user and key of its own (AWS only; needs --boundary)
- `--boundary` Permissions boundary (policy ARN) every IAM user ikit creates carries

#### `ikit res backend set`

Turn per-service keys on or off, or change the boundary. Takes effect on each workload's next apply

- `<NAME>`
- `--per-service-keys`
- `--no-per-service-keys` Back to the profile's keys; existing IAM users stay until `res keys rm` or `wl rm`
- `--boundary` Permissions boundary (policy ARN); "" clears it

#### `ikit res backend iam-policy`

Print the permissions boundary and the provisioning identity's policy that per-service keys need, for this backend's account. Apply them yourself (e.g. with Terraform)

- `<NAME>`

#### `ikit res backend test`

Check the backend's credentials: who they are, and for per-service keys the boundary

- `<NAME>`

#### `ikit res backend list`

List backends and the envs bound to them

#### `ikit res backend show`

- `<NAME>`

#### `ikit res backend rm`

Remove a backend (refused while bound or holding resources)

- `<NAME>`
- `-y`, `--yes`

#### `ikit res backend bind`

Create new resources of an env's workloads on these backends (one per API)

- `<ENV>`
- `<BACKENDS>`

#### `ikit res backend unbind`

Stop creating an env's resources of this API anywhere

- `<ENV>`
- `<API>`

### `ikit res keys`

IAM users ikit created for the workload's services (backends with per-service keys). Lists them without a subcommand

- `--all` Every workload's

#### `ikit res keys list`

List the workload's IAM users (or, with --all, every workload's)

- `--all`

#### `ikit res keys rm`

Delete the IAM user and keys of a service removed from the workload

- `<SERVICE>`
- `--keep` Forget them but leave them in IAM
- `-y`, `--yes`

### `ikit res rotate`

Give a service a new access key. The next `ikit apply` redeploys it with the new key and then deletes the old one

- `<SERVICE>`

## `ikit svc`

Manage individual services in a workload

### `ikit svc list`

List the workload's services

### `ikit svc add`

Add registry services to the workload, one or many at once. Each goes into the group of its registry category unless --group says otherwise; without services, pick them interactively. Takes effect on the next `ikit apply`.

e.g. `ikit svc add postgres@16`, `ikit svc add orders-api@^1.4 redis --group app`, `ikit svc add postgres@16 --name reports-db`.

- `<SERVICES>` SERVICE[@CONSTRAINT], space or comma separated, e.g. postgres@16 redis. Constraints: latest, 1.4.2, 16, ^1.4
- `-g`, `--group` Group for all of them: app, platform or data (default: each one's registry category)
- `--name` Instance name, to run a registry service under another name or twice (e.g. a second postgres). Only with a single service
- `--with-deps` Add missing dependencies without asking
- `--set` Env value: SERVICE.KEY=VALUE (repeatable), SERVICE being the instance name. Secrets come from prompts or IKIT_SECRET_<SERVICE>_<KEY>
- `--backend` Backend for one of a service's own buckets or queues: SERVICE.NEED=BACKEND (repeatable), SERVICE being the instance name, e.g. sim.jobs=rabbitmq. It must speak one of the APIs the need lists. Others go on the env's binding; interactively, a need with several candidate backends is asked about
- `--db` The postgres a service uses when the workload runs several: SERVICE=INSTANCE (repeatable), e.g. reports=pg-analytics. Same as `ikit svc db` after adding

### `ikit svc edit`

Change a service: move it to another group, switch its version constraint, and set, unset or generate env values, all in one step. Everything is checked against the result first, so a failed edit changes nothing. Takes effect on the next `ikit apply`.

e.g. `ikit svc edit postgres --group platform --to ^17 POSTGRES_DB=orders`.

- `<NAME>`
- `-g`, `--group` Move it to this group: app, platform or data. Its container joins that group's network, so the next apply recreates it
- `--to` New version constraint, e.g. ^17 or 17.2.0; the newest matching version is used
- `<VALUES>` KEY=VALUE for non-secret vars. A value can link to another service, filled in at deploy: KEY='template:{{service:worker.internal_url}}' (or <wl>/<name> across a link)
- `--secret` Secret var to set; prompts, or reads IKIT_SECRET_<SERVICE>_<KEY> (repeatable)
- `--unset` Var to unset (repeatable)
- `--generate` Generate (or regenerate) a secret the registry marks `generate:` (repeatable)

### `ikit svc show`

Show one service with its env schema

- `<NAME>`
- `--resolved` Show env values as the container gets them: references and templates resolved (e.g. `service:launchpad.internal_url` → `http://launchpad:3000`). Secrets stay masked

### `ikit svc upgrade`

Switch a service to the newest version matching its constraint, or --to a new one

- `<NAME>`
- `--to` New constraint, e.g. ^17 or 17.2.0

### `ikit svc deploy`

Deploy one exact version of a service: register it if the registry lacks it (spec copied from the version running now), pin its digest, switch the service to it and apply. If the apply fails, the previous version is put back and applied.

For pinned releases (UAT, prod): CI passes the version and the digest it pushed. A version that is already pinned to another digest is refused (the tag was moved), so what UAT tested is what prod runs; promote with the same --version and no --digest.

- `<NAME>`
- `--image` Image of a version not in the registry yet (default: the service's current repository tagged with --version)
- `--digest` The image's digest, sha256:… (default: resolved from the tag when the version is registered)
- `--no-rollback` Leave the failed version in place instead of rolling back
- `-y`, `--yes` Skip the confirmation prompt

### `ikit svc set`

Set or unset env values

- `<NAME>`
- `<VALUES>` KEY=VALUE for non-secret vars. A value can link to another service, filled in at deploy: KEY='template:{{service:worker.internal_url}}' (or <wl>/<name> across a link)
- `--secret` Secret var to set; prompts, or reads IKIT_SECRET_<SERVICE>_<KEY> (repeatable)
- `--unset`
- `--generate` Generate (or regenerate) a secret the registry marks `generate:` (repeatable). Services that read it pick the new value up on their next apply
- `--env-file` Set every value in a .env file, secrets included (vars the image marks secret go to the keychain). Empty values are skipped; KEY=VALUE arguments win over the file. A name the image doesn't declare is refused: declare it first with `ikit registry version set <service> <version> --onward --optional-env NAME`

### `ikit svc scale`

Run more (or fewer) containers of a service in this workload, e.g. 3 workers on one queue: `ikit svc scale sim-worker 3`. Overrides the registry version's `replicas`; `--reset` goes back to it. Refused for a service publishing host ports, or a data service with a volume. Takes effect on the next apply

- `<NAME>`
- `<REPLICAS>` Containers to run (at least 1)
- `--reset` Use the registry version's replicas again

### `ikit svc db`

Pick the postgres a service uses when the workload runs several (`ikit svc add postgres --name pg-analytics`): its DATABASE_URL, PGHOST and the like point there, its workers follow, and ikit makes its database user there. `--reset` goes back to the default one (the instance named `postgres`). Takes effect on the next apply, e.g. `ikit svc db reports pg-analytics`

- `<NAME>`
- `<INSTANCE>` The postgres instance in this workload
- `--reset` Use the default postgres again

### `ikit svc depends`

Set the other services of this workload a service starts after, on top of its registry version's `depends_on`: `ikit svc depends orders-worker orders-api migrate`. Replaces what it had; `--reset` clears it. Takes effect on the next apply

- `<NAME>`
- `<AFTER>` Services of this workload to start first
- `--reset` Start after only what the registry says

### `ikit svc harden`

Harden a service over its env's profile: run as a user, a read-only root with tmpfs paths, drop every capability (and add some back), no-new-privileges, limits and log rotation. Unset fields take the profile's value. Takes effect on the next apply, e.g. `ikit svc harden nginx --user 101 --tmpfs /var/cache/nginx --tmpfs /var/run`

- `<NAME>`
- `--user` uid[:gid] or a user name the image knows
- `--read-only`
- `--tmpfs` A writable in-memory path (repeatable; replaces the list)
- `--cap-drop-all`
- `--cap-add` A capability added back, e.g. NET_BIND_SERVICE (repeatable; replaces the list)
- `--no-new-privileges`
- `--pids-limit`
- `--memory` e.g. 512M
- `--cpus` e.g. 1.0
- `--log-max-size` Size of each log file, e.g. 10m
- `--log-max-file`
- `--unset` Clear a field so the profile's value applies, e.g. --unset user (repeatable)

### `ikit svc security`

Each service's hardening: its score now and after the next deploy, and what it runs with, its own settings marked

- `<NAME>` One service (default: every one)

### `ikit svc env`

Print the service's env as a .env file. The values set in this workload are lines; the image's defaults, vars filled at deploy (`from:`) and unset ones are comments. Secret values are left out unless --secrets, which asks first.

e.g. `ikit svc env authrs > authrs.env`, then `ikit svc set authrs --env-file authrs.env`.

- `<NAME>`
- `--secrets` Include secret values in clear text
- `-y`, `--yes` With --secrets: skip the confirmation

### `ikit svc env-history`

What changed in the service's env (every service's, without a name), newest first: who, when, and the value before and after (secrets by name only)

- `<NAME>`
- `--var` Only this var's changes
- `--limit` At most this many

### `ikit svc env-restore`

Put the service's env back to how it was before a change (and everything after it), from `ikit svc env-history`. Plain values come back; what wasn't set then is unset. A secret that had another value before has to be entered again: its old value isn't kept. Takes effect on the next `ikit apply`

- `<NAME>`
- `--to` The change's number (ID in `ikit svc env-history`)
- `--dry-run` Only show what it would do
- `-y`, `--yes` Skip the confirmation

### `ikit svc publish`

Publish container ports on the target's host, or stop publishing them. Takes effect on the next `ikit apply`.

Give only the container port (`80`, or `127.0.0.1::5432` for one address) and ikit picks a free host port from `ports.range` in config.yaml, skipping ports in use on the target and reserved ones. A port it picked stays the same until you remove it.

- `<NAME>`
- `<PORTS>` CONTAINER, BIND::CONTAINER or [BIND:]HOST:CONTAINER, each with an optional /udp, e.g. 80, 10.147.20.5::5432 or 8080:80 (repeatable). Without BIND it listens on 127.0.0.1 (this machine only); 0.0.0.0 publishes on every interface, which Docker opens past UFW and which envs in `ports.refuse_all_interfaces` refuse
- `--auto` Publish every port the registry declares for the service, at host ports ikit picks
- `--bind` With --auto: publish on this address only, e.g. 127.0.0.1
- `--remove` Host port to stop publishing (repeatable)

### `ikit svc rm`

Remove one or more services and their keychain secrets, e.g. `ikit svc rm redis worker`. `ikit sg rm <group>` removes a whole group

- `<NAMES>`
- `-y`, `--yes`

### `ikit svc secret`

Read a service's secret env values

#### `ikit svc secret show`

Print a secret env value in clear text. Works only for whoever can already read the org's secrets (the keychain, or a key the secrets file is encrypted to).

Only the value goes to stdout, so `$(ikit svc secret show api DB_PASS --yes)` works; mind shell history, scrollback and logs.

- `<NAME>`
- `<KEY>`
- `-y`, `--yes` Skip the confirmation prompt

## `ikit doctor`

Say what needs someone: failed deploys, targets that don't answer, containers that keep restarting or aren't up, each with the command that helps. Exits 2 when there is something

- `--all-orgs` Every org on this machine

## `ikit open`

Open the workload to browsers: publish the browser-facing ports (`public: true` in the registry: a UI, its API, a realtime socket) of it and the workloads it links to, on this machine (127.0.0.1) or --bind ADDR, each on a free port that then stays. Env vars reading `service:<name>.public_url` follow on the next `ikit apply`

- `--bind` The address to publish on: 127.0.0.1 (this machine only, the default), a private or ZeroTier address for your network
- `--status` Only show where each browser-facing port is reached; change nothing

## `ikit expose`

Expose a service on a domain through the target's reverse proxy, in one step: checks the proxy is there (never installs it: `ikit target edge install`) and that the domain's DNS points at the target, picks the port that faces browsers (`http`, else the first), adds the route. Takes effect on the next `ikit apply`, which writes, checks and reloads the Caddyfile and gets the certificate. `--check` only checks

- `<SERVICE>`
- `--domain` The domain, e.g. app.acme.com
- `--port` Container port number or registry port name (default: `http`, else the first)
- `--path` Path prefix, e.g. /api
- `--keep-prefix` With --path: pass the prefix on instead of stripping it, for apps served under a base path (e.g. /proxy on launchpad, or a Next.js basePath)
- `--check` Only check the proxy and DNS; change nothing

## `ikit version`

This build of ikit: its release, the git commit it was built from and when (`-o json` for tools such as ikit-console, which warns when it runs another build)

## `ikit ask`

Answer a question from what ikit knows, e.g. `ikit ask what is broken`. No AI is involved and nothing leaves this machine

- `<QUESTION>`

## `ikit env`

Whole environments: an app workload and the platform workload it uses

### `ikit env hardening`

Show each env's hardening profile, or set one: off, baseline (no-new-privileges, a pids limit, log rotation), restricted (also every capability dropped, a read-only root, memory and CPU limits) or custom (config.yaml `hardening.custom`). Services change on their next apply; `ikit plan` shows each field

- `<ENV>`
- `<PROFILE>`

### `ikit env list`

List environments: each app with its platform, state and address, and launches that didn't finish

### `ikit env check`

Check what a new environment needs, without changing anything. Exits 2 when something stops it

- `<NAME>` What it's called: lowercase letters and digits. Added to the org's environments
- `--target` Where it runs: a target, or `local` for this machine (attached if needed)
- `--recipe` Recipe folder holding env.yaml and env-up.sh (default: the last one used, or deploy/regere under the current folder)

### `ikit env new`

Create an environment on one machine, reachable from that machine: checks, then both workloads, secrets, hooks, ports and deploys. The email password comes from SMTP_PASS or a prompt and can wait

- `<NAME>` What it's called: lowercase letters and digits. Added to the org's environments
- `--target` Where it runs: a target, or `local` for this machine (attached if needed)
- `--recipe` Recipe folder holding env.yaml and env-up.sh (default: the last one used, or deploy/regere under the current folder)

### `ikit env connect`

Point an app at a platform on the same target, and deploy. Data is kept

- `<APP>` The app's workload
- `--platform` The platform's workload (default: picked from a list; the only one there is)
- `--recipe` Recipe folder (default: the last one used)
- `-y`, `--yes`

### `ikit env retry`

Try a launch that didn't finish again: from the deploys if it got that far, else from the start (what it made is removed first)

- `<NAME>`
- `-y`, `--yes`

### `ikit env undo`

Remove what `env new` made: both workloads with their data, buckets and queues. The name stays in the org

- `<NAME>`
- `-y`, `--yes`

## `ikit up`

Bring a whole env up from a recipe: asks for the domains and secrets once, works out the rest, shows what it would do, then sets up and deploys it. Run it again to repair or change the env

- `<RECIPE>` A recipe file, a folder with a recipe.yaml, or the name of a stack saved in the org (`ikit stack list`) (default: the last one used in the org)
- `--env` Env to bring up (default: the org's only one, else asked)
- `--set` Answer a question up front, or change an earlier answer: ui_domain=..., tenant=..., target.<role>=<target>. Secrets come from a prompt or IKIT_SECRET_<NAME>
- `--workload` Use this workload for a role, when ikit cannot tell which it is
- `--tls` How the domains are served (default: what the env uses, else acme)
- `--dry-run` Show what would change, and stop
- `-y`, `--yes` Skip the confirmation
