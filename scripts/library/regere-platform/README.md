# regere platform scripts

Org library scripts for a workload running launchpad, authrs, service-kit and workflow-engine.
They do what `yotta-infra/new-app-dev/init.sh` and `new-infra-setup.sh` did by hand. Values
come from the workload: internal URLs and DATABASE_URLs are filled in by ikit.

```bash
for f in scripts/library/regere-platform/*.sh scripts/library/regere-platform/*.sql; do
  ikit --org regere script add "$f"
done
```

| Script | When | Run |
|---|---|---|
| `launchpad-seed-services` | every apply (upserts) | `ikit hook add launchpad-services --script launchpad-seed-services --phase post-apply --param LAUNCHPAD_PUBLIC_URL=https://ikit-ui.regere.ai` |
| `workflow-engine-registry` | every apply (upserts) | `ikit hook add wf-registry --script workflow-engine-registry --phase post-apply` |
| `authrs-seed-tenant` | once per tenant | `ikit script run authrs-seed-tenant --param SEED_ADMIN_PASSWORD=...` (and again with `SEED_TENANT_ID=builder`) |
| `core-seed-tenant` | once per tenant, after authrs | `ikit script run core-seed-tenant` |

Routes: one domain, launchpad at `/`, dwigital-shell at `/dwigital` (prefix stripped,
`BASE_PATH=/dwigital`). `ikit expose launchpad --domain D` and
`ikit expose dwigital-shell --domain D --path /dwigital`, or the workload's Network tab.
Use `--keep-prefix` (the console's "Keep … in the request") for apps that expect the prefix.
