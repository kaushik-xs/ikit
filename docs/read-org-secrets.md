# Read an org's secrets by hand

`ikit` decrypts `secrets/org.age` for you whenever a command needs a secret. Sometimes you want
to look inside it yourself, for example to check a value after a grant or a restore. This page
shows how to do that with `age` and `jq`, using this machine's private key, which
`ikit identity create` writes to `~/.config/ikit/identity.txt`.

The commands print secret values to your terminal. Run them only in a private terminal, and
keep the output out of shared screens, logs and chat.

## Where the identity lives

ikit takes the private key from, in order:

1. `--identity-file <file>` (or `IKIT_IDENTITY_FILE`): an age key file, or an unencrypted SSH key
   with its `.pub` beside it.
2. `IKIT_AGE_IDENTITY`: the key itself (`AGE-SECRET-KEY-…`), for example in CI or during
   [recovery](team.md#recovery).
3. `~/.config/ikit/identity.txt`, readable by you only (mode 600).

ikit never keeps secrets or keys in the OS keychain. A key an older ikit left there is moved to
`~/.config/ikit/identity.txt` the first time ikit looks for it.

## Any shell

```sh
age -d -i ~/.config/ikit/identity.txt ~/.ikit/orgs/<org>/secrets/org.age | jq .secrets
```

Replace `<org>` with the org name, e.g. `regere`. If you set `IKIT_HOME`, use
`$IKIT_HOME/orgs/<org>` instead of `~/.ikit/orgs/<org>`. An environment with its own file (see
`ikit org secrets split`) is `secrets/<env>.age`.

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| `age: error: … no such file` for the identity | This machine has no key yet: run `ikit identity create`. |
| `age: error: no identity matched any of the recipients` | Your key isn't granted on this org yet. See [Join the regere org](join-regere-org.md). |
| No `secrets/org.age` in the org | The org is from an older ikit and still has its secrets in the keychain. Run `ikit --org <org> org secrets init` to move them. |
