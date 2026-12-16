# Create a database in the console, and where its data lives

This guide adds Postgres, runs it, and shows the volume that holds its data. The screenshots
use a sample org, `demo`, and a target named `my-server`.

You need an org with a target attached, and ikit built with automatic volumes.

## 1. Add Postgres to the registry

**Services → Add service.** Under *Official data images*, pick **postgres**, then **Next**.
Pick the version on the next step, check the name and that the category is **data**, then
**Next** again.

![Picking postgres](images/database-volumes/1-pick-postgres.jpg)

## 2. Give it its env, and leave Volumes empty

Paste this into **Import a .env**. Without a password variable Postgres won't start.

```
POSTGRES_USER=postgres
POSTGRES_PASSWORD=
POSTGRES_DB=postgres
```

The empty password is deliberate: ikit generates one and keeps it in the org's encrypted
secrets file.

Leave **Volumes** empty. ikit reads the volume the image declares and names it `data`. Type
`NAME:/PATH` only to override that. Click **Add the service**.

![Env and the Volumes field](images/database-volumes/2-env-and-volumes.jpg)

## 3. Check the volume was recorded

**Services → postgres**, then **⋯ → Show more…** on the version. **Volumes** reads
`data:/var/lib/postgresql`.

![Version details](images/database-volumes/3-version-details.jpg)

## 4. Run it

**Workloads → Create a workload.** Choose the environment and target, pick **postgres**, and
continue to the values. Nothing needs typing: the password shows as **auto**. Click through
to **Review**, then **Create and deploy**.

![Workload values](images/database-volumes/4-workload-values.jpg)

To use it with your platform services, pick them in the same workload (or add them later with
**Add services**). A service that asks for a `DATABASE_URL` gets its own database and user in
this Postgres; ikit creates them on deploy (the `create-service-dbs` hook). You don't create
them by hand. If that hook fails on a first deploy because Postgres was still starting, deploy
again.

## 5. See the attached volume

Open the workload and its **Services** tab. Scroll the table right to **Volumes**:

![The attached volume](images/database-volumes/5-workload-volumes.jpg)

The name is `<workload>_<service>_<volume>`, here `dev-data_postgres_data`. To check on the
server:

```bash
docker volume ls --filter name=postgres_data
```

A data service with no volume shows **⚠ no volume** in this column.

## What keeps the data, and what doesn't

| Action | Data |
|---|---|
| Restart, redeploy, container recreated | Kept |
| `ikit destroy` | Kept, and used again on the next deploy |
| `ikit destroy --volumes`, or removing the workload | **Deleted** |

- **A volume is not a backup.** It lives on one machine. Set up backups separately.
- **Postgres major upgrades don't migrate data.** From 18 on, each major version keeps its
  data in its own folder inside the volume, so a new major starts empty. Don't move to a new
  major without a dump and restore.
- **Services added before automatic volumes have none.** Delete and add them again, or use
  **Add volumes** on the service's page and redeploy.
