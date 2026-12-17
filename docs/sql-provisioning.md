# Setting up a database: ikit's docker-entrypoint-initdb.d

Compose sets up a Postgres by mounting a folder of scripts into the image:

```yaml
volumes:
  - ./docker/postgres/init:/docker-entrypoint-initdb.d
```

ikit does the same job in two layers. Neither needs a file on the server.

| In compose's init folder | In ikit |
|---|---|
| a role and a database per service | automatic: a service with `DB_NAME`, `DB_USER` and `DB_PASSWORD` gets them (`create-service-dbs`), and its `DATABASE_URL` is built from them |
| extensions, schemas, grants, seed rows | a SQL hook that keeps its files |

## A SQL hook that keeps its files

The files run in name order, like the init folder, and each is recorded in the database
(`_ikit_hook_ledger`). That makes three differences from compose, all in your favour:

- **It runs on a database that already has data.** Compose only runs the folder when the
  volume is empty.
- **New files run on the next deploy.** Add `002-…sql` later and only that file runs.
- **Edits are caught.** Changing a file that already ran is refused at the next deploy,
  except files named `R__*.sql`, which run again whenever they change (views, functions).

### In the console

Workload → **Hooks** → **Add SQL**. Give a hook name (`initdb`), a file name
(`001-extensions.sql`), the database service, and the SQL. For a database other than the
service's own, give its name (one hook per database). **Runs: before the apps start** is the
initdb behaviour. Use the same hook name again to add more files.

### With the CLI

```bash
ikit hook add initdb --service postgres --database platform_gw --phase post-data --source ./init --store
```

`--source` is a `.sql` file or a folder of them; `--store` copies their contents into the hook.
Later:

```bash
ikit hook files initdb --add ./init/002-seed.sql
```

```bash
ikit hook files initdb
```

## What a file can't do

Each file runs in one transaction, in one database, together with its ledger row:

- **No `CREATE DATABASE` / `DROP DATABASE`.** Postgres refuses them in a transaction. Give the
  service `DB_NAME`, `DB_USER` and `DB_PASSWORD` instead.
- **No `\c`.** Make one hook per database with `--database`.
- **No `BEGIN` / `COMMIT`.** ikit adds them.
- **No passwords.** The SQL is kept unencrypted in the org's state. A role that needs a
  password comes from `create-service-dbs`, or from a script whose params read a secret.

Removing a file or a hook doesn't undo what it did in the database.
