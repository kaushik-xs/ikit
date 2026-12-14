//! Recipes: a whole environment (its workloads, services, hooks and domains) written down
//! once, so `ikit up` only has to ask for what it cannot work out.
//!
//! Values are literal text with `{{placeholder}}`s:
//! - `{{<ask>}}`: an answer, e.g. `{{ui_domain}}`
//! - `{{scheme}}`, `{{port}}`, `{{secure}}`: `https`, `443` and `true`, or `http`, `80` and
//!   `false` when TLS is off
//! - `{{egress.<role>}}`: the addresses the role's host is seen calling from
//! - `{{<generated>.private}}`, `{{<generated>.public}}`: a generated key pair
//! - `{{<role>/<service>.<VAR>}}`: an env value of a service of an earlier role, with an
//!   optional `[from..to]` slice, e.g. `{{platform/platform-gw.APP_KEY_SEED[0..8]}}`

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::hook::HookPhase;
use crate::registry::Category;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The workload it was saved from (`ikit wl save-stack`), to save it again from there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_from: Option<String>,
    /// A `registry.yaml` to merge into the org's registry, relative to the recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
    /// Library scripts to add, relative to the recipe.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<String>,
    /// Private image registries the targets must be able to pull from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logins: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<Ask>,
    /// Key pairs ikit makes once per env and keeps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generate: Vec<Generated>,
    /// In deploy order.
    pub workloads: Vec<RecipeWorkload>,
    /// Requests made after the deploy to prove it works.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    Domain,
    Secret,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskScope {
    /// Asked once, then used by every env of the org.
    Org,
    #[default]
    Env,
}

/// Something ikit cannot work out, asked once and remembered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    pub name: String,
    pub kind: AskKind,
    pub prompt: String,
    #[serde(default)]
    pub scope: AskScope,
    /// Used without asking; change it with `--set`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Domains: the role whose host it points to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Domains: the word that stands for it in a name, e.g. `ui` in `qa-ui.acme.dev`; used
    /// to suggest the others once one is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Secrets: `service.VAR`s that may already hold it in one of the org's workloads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reuse: Vec<String>,
    /// Shown as a hint, never used as the answer: e.g. the value the workload a stack was
    /// saved from had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Generated {
    pub name: String,
    pub kind: GeneratedKind,
    /// `service.VAR`s holding an existing pair, kept when the workload is adopted.
    pub private: String,
    pub public: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GeneratedKind {
    /// A Web Push (VAPID) P-256 key pair, base64url.
    Vapid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeWorkload {
    pub role: String,
    pub groups: BTreeMap<Category, Vec<String>>,
    /// `service -> VAR -> value`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<RecipeHook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<RecipeRoute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeHook {
    pub name: String,
    pub script: String,
    pub phase: HookPhase,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeRoute {
    pub service: String,
    pub host: String,
    /// Passed on to the service, not stripped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub url: String,
    /// Statuses that mean it works.
    pub expect: Vec<u16>,
}

/// One `{{…}}`, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placeholder<'a> {
    /// An answer, `scheme`, `egress.<role>` or `<generated>.<half>`.
    Name(&'a str),
    /// Another workload's service env value.
    Env {
        role: &'a str,
        service: &'a str,
        var: &'a str,
        slice: Option<(usize, usize)>,
    },
}

impl<'a> Placeholder<'a> {
    pub fn parse(s: &'a str) -> Result<Self, String> {
        let bad = || format!("invalid placeholder `{{{{{s}}}}}`");
        let Some((role, rest)) = s.split_once('/') else {
            return if s.contains('[') || s.is_empty() {
                Err(bad())
            } else {
                Ok(Self::Name(s))
            };
        };
        let (rest, slice) = match rest.strip_suffix(']').and_then(|r| r.split_once('[')) {
            Some((r, range)) => {
                let (a, b) = range.split_once("..").ok_or_else(bad)?;
                let a: usize = a.parse().map_err(|_| bad())?;
                let b: usize = b.parse().map_err(|_| bad())?;
                if a >= b {
                    return Err(bad());
                }
                (r, Some((a, b)))
            }
            None if rest.contains('[') => return Err(bad()),
            None => (rest, None),
        };
        let (service, var) = rest.split_once('.').ok_or_else(bad)?;
        Ok(Self::Env {
            role,
            service,
            var,
            slice,
        })
    }
}

impl Recipe {
    pub fn parse(yaml: &str) -> Result<Self, String> {
        let r: Self = serde_yaml_ng::from_str(yaml).map_err(|e| e.to_string())?;
        r.validate()?;
        Ok(r)
    }

    pub fn ask(&self, name: &str) -> Option<&Ask> {
        self.asks.iter().find(|a| a.name == name)
    }

    /// Each service's group and name in the workload; a pinned entry (`core@1.4.2`) without
    /// its version, an instance (`web-admin=web@1.4.2`) by its own name.
    pub fn services(w: &RecipeWorkload) -> impl Iterator<Item = (Category, &str)> {
        Self::pinned(w).map(|(g, s, _)| (g, s))
    }

    /// [`Recipe::services`] with each entry's version: `core@1.4.2` (or `core@^1.4`) runs that
    /// version, so a stack deploys the same versions every time; plain `core` takes the newest.
    pub fn pinned(w: &RecipeWorkload) -> impl Iterator<Item = (Category, &str, Option<&str>)> {
        Self::entries(w).map(|(g, name, _, v)| (g, name, v))
    }

    /// `(group, name in the workload, registry service, version)` of each entry. A second
    /// copy of a service is an instance with its own name: `web-admin=web@1.4.2` runs the
    /// registry's `web` as `web-admin`; plain `web@1.4.2` runs it as `web`.
    pub fn entries(
        w: &RecipeWorkload,
    ) -> impl Iterator<Item = (Category, &str, &str, Option<&str>)> {
        w.groups.iter().flat_map(|(g, s)| {
            s.iter().map(|s| {
                let (service, v) = match s.split_once('@') {
                    Some((name, v)) => (name, Some(v)),
                    None => (s.as_str(), None),
                };
                match service.split_once('=') {
                    Some((name, registry)) => (*g, name, registry, v),
                    None => (*g, service, service, v),
                }
            })
        })
    }

    /// Services that only `role` runs: what an existing workload of that role is known by.
    /// Data services (postgres, redis, ...) run in most workloads, so they never tell one apart.
    pub fn distinctive(&self, role: &str) -> BTreeSet<&str> {
        let others: BTreeSet<&str> = self
            .workloads
            .iter()
            .filter(|w| w.role != role)
            .flat_map(|w| Self::services(w).map(|(_, s)| s))
            .collect();
        self.workloads
            .iter()
            .filter(|w| w.role == role)
            .flat_map(Self::services)
            .filter(|(c, s)| *c != Category::Data && !others.contains(s))
            .map(|(_, s)| s)
            .collect()
    }

    fn validate(&self) -> Result<(), String> {
        if !crate::is_slug(&self.name) {
            return Err(format!(
                "recipe name `{}`: use {}",
                self.name,
                crate::SLUG_RULE
            ));
        }
        if self.workloads.is_empty() {
            return Err("the recipe has no workloads".into());
        }
        let mut names = BTreeSet::new();
        for n in self
            .asks
            .iter()
            .map(|a| &a.name)
            .chain(self.generate.iter().map(|g| &g.name))
        {
            let plain = n.starts_with(|c: char| c.is_ascii_lowercase())
                && n.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !plain
                || ["scheme", "port", "secure", "egress"].contains(&n.as_str())
                || !names.insert(n)
            {
                return Err(format!("ask `{n}`: names are unique, a-z, 0-9 and `_`"));
            }
        }
        let mut roles: Vec<&str> = Vec::new();
        for w in &self.workloads {
            if !crate::is_slug(&w.role) || roles.contains(&w.role.as_str()) {
                return Err(format!("role `{}` is listed twice or not a slug", w.role));
            }
            let mut seen = BTreeSet::new();
            for (_, s, registry, _) in Self::entries(w) {
                if !crate::is_slug(s) || !crate::is_slug(registry) {
                    return Err(format!(
                        "role `{}`: `{s}={registry}`: an instance is <name>=<service>[@version]",
                        w.role
                    ));
                }
                if !seen.insert(s) {
                    return Err(format!("role `{}` runs `{s}` twice", w.role));
                }
            }
            for (_, s, v) in Self::pinned(w) {
                if let Some(v) = v
                    && v.parse::<crate::VersionConstraint>().is_err()
                {
                    return Err(format!(
                        "role `{}`: `{s}@{v}`: give a version such as {s}@1.4.2",
                        w.role
                    ));
                }
            }
            // Values may read roles before this one, and none of its own.
            let services: BTreeSet<&str> = Self::services(w).map(|(_, s)| s).collect();
            let known = |s: &str| match services.contains(s) {
                true => Ok(()),
                false => Err(format!("role `{}` has no service `{s}`", w.role)),
            };
            for (svc, vars) in &w.env {
                known(svc)?;
                for v in vars.values() {
                    self.check_value(v, &roles)?;
                }
            }
            for h in &w.hooks {
                for v in h.params.values() {
                    self.check_value(v, &roles)?;
                }
            }
            for r in &w.routes {
                known(&r.service)?;
                self.check_value(&r.host, &[])?;
            }
            roles.push(&w.role);
        }
        for a in &self.asks {
            if let Some(r) = &a.role
                && !roles.contains(&r.as_str())
            {
                return Err(format!("ask `{}`: no role `{r}`", a.name));
            }
            if a.kind == AskKind::Domain && a.role.is_none() {
                return Err(format!("ask `{}`: a domain needs `role`", a.name));
            }
        }
        for c in &self.checks {
            self.check_value(&c.url, &[])?;
        }
        Ok(())
    }

    fn check_value(&self, value: &str, earlier: &[&str]) -> Result<(), String> {
        for p in crate::template::template_refs(value)? {
            let ok = match Placeholder::parse(p)? {
                Placeholder::Name("scheme" | "port" | "secure") => true,
                Placeholder::Name(n) => match n.split_once('.') {
                    Some(("egress", role)) => self.workloads.iter().any(|w| w.role == role),
                    Some((g, half)) => {
                        self.generate.iter().any(|x| x.name == g)
                            && ["private", "public"].contains(&half)
                    }
                    None => self.ask(n).is_some(),
                },
                Placeholder::Env { role, .. } => earlier.contains(&role),
            };
            if !ok {
                return Err(format!("`{{{{{p}}}}}` names nothing the recipe knows here"));
            }
        }
        Ok(())
    }
}

/// Suggests a domain from one already given: `qa-ui.acme.dev` with label `ui` gives
/// `qa-api.acme.dev` for label `api`; without the word, the new label is put in front.
pub fn suggest_domain(known: &str, known_label: &str, label: &str) -> Option<String> {
    let (first, rest) = known.split_once('.')?;
    let mut parts: Vec<&str> = first.split('-').collect();
    match parts.iter_mut().rev().find(|p| **p == known_label) {
        Some(p) => {
            *p = label;
            Some(format!("{}.{rest}", parts.join("-")))
        }
        None => Some(format!("{first}-{label}.{rest}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = "
name: demo
asks:
- {name: ui, kind: domain, prompt: UI, role: app, label: ui}
- {name: pass, kind: secret, prompt: Pass, scope: org}
generate:
- {name: vapid, kind: vapid, private: mf.PRIV, public: mf.PUB}
workloads:
- role: platform
  groups: {data: [postgres], platform: [gw]}
  env: {gw: {IPS: '{{egress.app}}', K: '{{vapid.private}}'}}
- role: app
  groups: {data: [postgres], app: [web]}
  env: {web: {KEY: 'k_{{platform/gw.SEED[0..8]}}', URL: '{{scheme}}://{{ui}}'}}
  routes: [{service: web, host: '{{ui}}'}]
checks: [{name: UI, url: '{{scheme}}://{{ui}}/', expect: [200]}]
";

    /// Every predefined stack in the repo's `deploy/` folder parses.
    #[test]
    fn repo_stacks_parse() {
        let deploy = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
        let mut seen = 0;
        for dir in std::fs::read_dir(&deploy).unwrap().flatten() {
            let file = dir.path().join("recipe.yaml");
            if let Ok(yaml) = std::fs::read_to_string(&file) {
                Recipe::parse(&yaml).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
                seen += 1;
            }
        }
        assert!(seen >= 2, "expected deploy/regere and deploy/regere-app");
    }

    #[test]
    fn services_can_be_pinned_to_a_version() {
        let r = Recipe::parse(&OK.replace("app: [web]", "app: [web@1.4.2]")).unwrap();
        let app = &r.workloads[1];
        assert!(Recipe::services(app).any(|(_, s)| s == "web"), "bare name");
        assert!(Recipe::pinned(app).any(|(_, s, v)| s == "web" && v == Some("1.4.2")));
        let bad = Recipe::parse(&OK.replace("app: [web]", "app: [web@nope]")).unwrap_err();
        assert!(bad.contains("web@nope"), "{bad}");
    }

    /// A second copy of a service is an instance under its own name; env and routes use it.
    #[test]
    fn instances_run_a_service_under_another_name() {
        let yaml = OK
            .replace("app: [web]", "app: [web@1.4.2, web-admin=web@1.4.2]")
            .replace(
                "routes: [{service: web, host: '{{ui}}'}]",
                "routes: [{service: web, host: '{{ui}}'}, {service: web-admin, host: '{{ui}}'}]",
            );
        let r = Recipe::parse(&yaml).unwrap();
        let app = &r.workloads[1];
        assert!(
            Recipe::entries(app)
                .any(|(_, n, reg, v)| n == "web-admin" && reg == "web" && v == Some("1.4.2"))
        );
        assert!(Recipe::entries(app).any(|(_, n, reg, _)| n == "web" && reg == "web"));
        let twice = OK.replace("app: [web]", "app: [web, web=web@1.4.2]");
        assert!(Recipe::parse(&twice).unwrap_err().contains("twice"));
        let bad = OK.replace("app: [web]", "app: [Admin=web]");
        assert!(Recipe::parse(&bad).is_err());
    }

    /// A one-role stack is not mistaken for any workload that runs postgres.
    #[test]
    fn data_services_tell_no_workload_apart() {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/regere-app/recipe.yaml");
        let r = Recipe::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
        let known = r.distinctive("app");
        assert!(known.contains("launchpad") && known.contains("dwigital-shell"));
        assert!(
            !known.contains("postgres") && !known.contains("redis") && !known.contains("rabbitmq")
        );
    }

    #[test]
    fn parses_and_tells_roles_apart() {
        let r = Recipe::parse(OK).unwrap();
        assert_eq!(r.distinctive("platform"), ["gw"].into());
        assert_eq!(r.distinctive("app"), ["web"].into());
    }

    #[test]
    fn refuses_unknown_and_forward_references() {
        for (from, to) in [
            ("{{ui}}/", "{{nope}}/"),
            ("{{egress.app}}", "{{app/web.X}}"),
            ("{{vapid.private}}", "{{vapid.secret}}"),
            ("[0..8]", "[8..0]"),
            ("service: web", "service: gw"),
            ("role: app, label", "role: web, label"),
        ] {
            assert!(OK.contains(from), "{from}");
            assert!(Recipe::parse(&OK.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn parses_placeholders() {
        assert_eq!(
            Placeholder::parse("platform/platform-gw.SEED[8..48]"),
            Ok(Placeholder::Env {
                role: "platform",
                service: "platform-gw",
                var: "SEED",
                slice: Some((8, 48))
            })
        );
        assert_eq!(Placeholder::parse("a.b"), Ok(Placeholder::Name("a.b")));
        assert!(Placeholder::parse("p/gw").is_err());
    }

    #[test]
    fn suggests_domains() {
        assert_eq!(
            suggest_domain("ikit-ui.regere.ai", "ui", "gw").as_deref(),
            Some("ikit-gw.regere.ai")
        );
        assert_eq!(
            suggest_domain("ui.acme.dev", "ui", "api").as_deref(),
            Some("api.acme.dev")
        );
        assert_eq!(
            suggest_domain("qa.acme.dev", "ui", "api").as_deref(),
            Some("qa-api.acme.dev")
        );
    }
}
