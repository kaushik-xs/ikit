# Platform gateway: registering the services behind it

```
app ──https://<gateway domain>/<slug>/… + API key──▶ platform-gw ──▶ http://<service>:<port>/…
```

The platform workload holds `postgres`, `platform-gw` and the services behind it. After each
deploy the `gw-seed` hook (ikit attaches it) writes platform-gw's database: one row per
service that declares itself, and one API key for the apps. It is safe to re-run.

## 1. Each service says where it sits

Add these to the service's env (paste them into **Import a .env** when adding it, or use its
**Env** card later). No service is named in the script.

| Var | Meaning | Default |
|---|---|---|
| `GATEWAY_SLUG` | the path, `<gateway>/<slug>/…` | required |
| `GATEWAY_UPSTREAM` | where to forward, `http://<service name>:<port>` | required |
| `GATEWAY_NAME` | name in the gateway's console | the slug |
| `GATEWAY_TIMEOUT_MS` | 100 to 600000 | 30000 |
| `GATEWAY_STRIP_PREFIX` | `false` keeps `/<slug>` in the path | `true` |

Keep these slugs: the app side (`seed-app`) expects them.

```
# load-optimizer
GATEWAY_SLUG=load-optimizer
GATEWAY_UPSTREAM=http://load-optimizer:3050
GATEWAY_TIMEOUT_MS=120000

# simulation-service-v2 (the API only, not its workers)
GATEWAY_SLUG=simulation
GATEWAY_UPSTREAM=http://simulation-service-v2:8005

# yard-recom
GATEWAY_SLUG=yard-recom
GATEWAY_UPSTREAM=http://yard-recom:3060

# message-flow
GATEWAY_SLUG=message-flow
GATEWAY_UPSTREAM=http://message-flow:8080

# common-services
GATEWAY_SLUG=common-services
GATEWAY_UPSTREAM=http://common-services:80
GATEWAY_TIMEOUT_MS=120000
GATEWAY_STRIP_PREFIX=false
```

Not behind the gateway:
- **Simulation workers** take jobs from a queue and serve no HTTP. Give them no `GATEWAY_*`.
- **Sockudo** speaks WebSocket, which the gateway doesn't carry. Give it its own route.

## 2. The gateway's settings

Adding `platform-gw` to the registry declares these; give the workload the first two when you
have them. Until both are set, services are registered and no key is issued.

| Var | Meaning |
|---|---|
| `APP_TENANT` | tenant ID of the apps' key |
| `APP_ALLOWED_IPS` | IPs or CIDRs the apps call from, comma separated |
| `APP_KEY_SEED` | generated; the key is derived from it |
| `GW_PROXY__TRUSTED_PROXIES` | defaults to Docker's networks, so a route's reverse proxy isn't mistaken for the caller |

```bash
ikit --wl <platform> svc set platform-gw APP_TENANT=<tenant> APP_ALLOWED_IPS=<ip>
```

```bash
ikit --wl <platform> apply
```

## 3. Publish it on your domain

Point the domain's DNS at the target, then:

```bash
ikit --wl <platform> route add platform-gw --port proxy --host <gateway domain>
```

```bash
ikit --wl <platform> apply
```

## 4. Give the app the URL and key

The key is `pgw_<first 8 characters of the seed>_<the next 40>`:

```bash
ikit --wl <platform> svc secret show platform-gw APP_KEY_SEED --yes
```

`launchpad` must declare `PLATFORM_GW_URL` (env) and `PLATFORM_GW_API_KEY` (secret env) in the
registry. Then:

```bash
ikit --wl <app> svc set launchpad PLATFORM_GW_URL=https://<gateway domain>
```

```bash
ikit --wl <app> svc set launchpad --secret PLATFORM_GW_API_KEY
```

## Check it

```bash
curl -i -H "X-Api-Key: <key>" https://<gateway domain>/yard-recom/health
```

`401` means the key is wrong, `403` that it may not call that service or your address isn't
allowed, `404` that the slug isn't registered, `502` that the upstream is down.
