//! End-to-end tests of the `ikit` binary against a throwaway home directory.
//!
//! The default tests need nothing installed. `docker_round_trip` deploys real containers and
//! is ignored unless asked for: `cargo test -p ikit-cli --test cli -- --ignored`.

use std::path::Path;
use std::process::{Command, Output};

struct Ikit {
    home: tempfile::TempDir,
    org: String,
    /// A throwaway private key, so no test reads or moves this machine's own (the identity
    /// file or an old keychain entry).
    key: String,
}

/// A new private key, not stored anywhere.
fn throwaway_key() -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_ikit"))
        .args(["-o", "json", "identity", "create", "--print-only"])
        .env("HOME", std::env::temp_dir())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pair: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    pair["private"].as_str().unwrap().to_owned()
}

/// A redis the tests deploy: the built-ins carry valkey instead.
const TEST_EXTRA: &str = include_str!("../../ikit-app/testdata/registry-extra.yaml");

const TEST_REDIS: &str = r#"
services:
  - name: redis
    category: data
    versions:
      - version: "7.4.1"
        image: redis:7.4.1
        ports: [{container: 6379, name: redis}]
        volumes: [{name: data, path: /data}]
        healthcheck: {command: [redis-cli, ping], interval: 10s, timeout: 3s, retries: 5}
"#;

impl Ikit {
    /// A fresh ikit home with one org. The org name is unique per process so Docker
    /// projects from parallel or leftover runs never collide.
    fn new(tag: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let org = format!("it{tag}{}", std::process::id());
        let ikit = Self {
            home,
            org,
            key: throwaway_key(),
        };
        ikit.ok(&["init"]);
        ikit.ok(&["org", "create", &ikit.org.clone()]);
        // A new org's registry is empty; the tests deploy the built-ins, the services that
        // used to be built in (mysql, nginx, traefik) and a redis.
        ikit.ok(&["registry", "builtin", "add", "postgres", "valkey"]);
        for (file, yaml) in [
            ("test-extra.yaml", TEST_EXTRA),
            ("test-redis.yaml", TEST_REDIS),
        ] {
            let path = ikit.home.path().join(file);
            std::fs::write(&path, yaml).unwrap();
            ikit.ok(&["registry", "import", &path.display().to_string()]);
        }
        ikit
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.org, args)
    }

    fn run_in(&self, org: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ikit"))
            .args([
                "--home",
                &self.home.path().display().to_string(),
                "--org",
                org,
                "--no-input",
            ])
            .args(args)
            .env_remove("IKIT_WL")
            .env_remove("IKIT_ORG")
            .env_remove("IKIT_IDENTITY_FILE")
            .env("IKIT_AGE_IDENTITY", &self.key)
            // ~/.config/ikit/identity.txt is under the test's home, never the real one.
            .env("HOME", self.home.path())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "ikit {args:?} failed ({}):\n{}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut all = vec!["-o", "json"];
        all.extend(args);
        serde_json::from_str(&self.ok(&all)).unwrap()
    }

    fn wl(&self) -> String {
        format!("dev-wl-{}-00001", self.org)
    }
}

#[test]
fn workload_definition_round_trip() {
    let ikit = Ikit::new("def");
    ikit.ok(&["target", "attach", "vm", "laptop", "--local"]);
    ikit.ok(&["wl", "create", "--env", "dev", "--target", "laptop"]);
    ikit.ok(&["sg", "add", "data", "--services", "redis@7"]);
    ikit.ok(&["sg", "add", "platform", "--services", "nginx"]);

    let wl = ikit.json(&["wl", "show"]);
    let services: Vec<&str> = wl["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(services, ["nginx", "redis"]);

    let compose = ikit.ok(&["render"]);
    assert!(compose.contains("image: redis:7.4.1"), "{compose}");

    let plan = ikit.json(&["plan"]);
    assert_eq!(plan["plan"]["first_apply"], true);
    assert_eq!(plan["plan"]["changes"].as_array().unwrap().len(), 2);

    // Nothing applied yet: no drift, and nothing is outdated against the seeds.
    ikit.ok(&["status", "--drift"]);
    assert_eq!(ikit.json(&["registry", "outdated"]), serde_json::json!([]));
}

#[test]
fn services_add_edit_and_remove_one_by_one_or_in_bulk() {
    let ikit = Ikit::new("svc");
    ikit.ok(&["target", "attach", "vm", "laptop", "--local"]);
    ikit.ok(&["wl", "create", "--env", "dev", "--target", "laptop"]);
    let groups = |ikit: &Ikit| -> Vec<(String, String)> {
        ikit.json(&["svc", "list"])
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["name"].as_str().unwrap().to_owned(),
                    s["group"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };

    // One at a time, in the group of its registry category.
    ikit.ok(&["svc", "add", "redis@7"]);
    // Several at once, and a second redis under its own name.
    ikit.ok(&["svc", "add", "nginx", "traefik", "--group", "app"]);
    ikit.ok(&["svc", "add", "redis@7", "--name", "cache"]);
    assert_eq!(
        groups(&ikit),
        [
            ("nginx".into(), "app".into()),
            ("traefik".into(), "app".into()),
            ("cache".into(), "data".into()),
            ("redis".into(), "data".into()),
        ]
    );
    let dup = ikit.run(&["svc", "add", "redis@7"]);
    assert!(!dup.status.success());
    let both = ikit.run(&["svc", "add", "redis", "nginx", "--name", "x"]);
    assert!(!both.status.success());

    // Edit: move groups; a failing edit changes nothing.
    ikit.ok(&["svc", "edit", "cache", "--group", "platform"]);
    let bad = ikit.run(&["svc", "edit", "traefik", "--group", "data", "NOPE=1"]);
    assert!(!bad.status.success());
    assert_eq!(
        groups(&ikit),
        [
            ("nginx".into(), "app".into()),
            ("traefik".into(), "app".into()),
            ("cache".into(), "platform".into()),
            ("redis".into(), "data".into()),
        ]
    );
    assert!(!ikit.run(&["svc", "edit", "cache"]).status.success());

    // Remove several at once.
    ikit.ok(&["svc", "rm", "nginx", "traefik", "--yes"]);
    assert_eq!(
        groups(&ikit),
        [
            ("cache".into(), "platform".into()),
            ("redis".into(), "data".into()),
        ]
    );
}

#[test]
fn outdated_exits_2_and_lists_services() {
    let ikit = Ikit::new("old");
    ikit.ok(&["target", "attach", "vm", "laptop", "--local"]);
    ikit.ok(&["wl", "create", "--env", "dev", "--target", "laptop"]);
    ikit.ok(&["sg", "add", "data", "--services", "redis@7"]);
    ikit.ok(&[
        "registry",
        "version",
        "add",
        "redis",
        "7.4.2",
        "--image",
        "redis:7.4.2",
    ]);

    let out = ikit.run(&["-o", "json", "registry", "outdated"]);
    assert_eq!(out.status.code(), Some(2));
    let rows: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rows[0]["service"], "redis");
    assert_eq!(rows[0]["wanted"], "7.4.2");

    ikit.ok(&["svc", "upgrade", "redis"]);
    ikit.ok(&["registry", "outdated"]);
}

#[test]
fn saved_stacks_live_in_the_org_and_launch_by_name() {
    let ikit = Ikit::new("stk");
    ikit.ok(&["target", "attach", "vm", "laptop", "--local"]);
    ikit.ok(&["wl", "create", "--env", "dev", "--target", "laptop"]);
    ikit.ok(&["sg", "add", "data", "--services", "redis@7"]);
    let wl = ikit.wl();
    ikit.ok(&[
        "--wl",
        &wl,
        "wl",
        "save-stack",
        "shop-1",
        "--description",
        "Shop",
    ]);
    let stacks = ikit.json(&["stack", "list"]);
    assert_eq!(stacks[0]["name"], "shop-1");
    assert_eq!(stacks[0]["description"], "Shop");
    assert!(
        stacks[0]["services"][0]
            .as_str()
            .unwrap()
            .starts_with("redis@7")
    );
    assert!(
        !ikit
            .run(&["--wl", &wl, "wl", "save-stack", "shop-1"])
            .status
            .success(),
        "no overwrite without --replace"
    );
    // By name, from any folder: the org's stack.
    let plan = ikit.json(&[
        "up",
        "shop-1",
        "--env",
        "qa",
        "--set",
        "target.data=laptop",
        "--dry-run",
    ]);
    assert!(plan["plan"].is_object(), "{plan}");
    ikit.ok(&["stack", "rm", "shop-1", "--yes"]);
    assert_eq!(ikit.json(&["stack", "list"]), serde_json::json!([]));
}

#[test]
fn orgs_are_isolated() {
    let a = Ikit::new("a");
    a.ok(&["target", "attach", "vm", "laptop", "--local"]);
    a.ok(&["wl", "create", "--env", "dev", "--target", "laptop"]);
    let other = format!("{}b", a.org);
    a.ok(&["org", "create", &other]);
    let theirs = a.run_in(&other, &["-o", "json", "wl", "list"]);
    assert!(theirs.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&theirs.stdout).unwrap(),
        serde_json::json!([])
    );
    assert!(
        a.home
            .path()
            .join("orgs")
            .join(&other)
            .join("state.db")
            .exists()
    );
}

#[test]
fn scripts_round_trip_and_run_locally() {
    let ikit = Ikit::new("scr");
    ikit.ok(&["target", "attach", "vm", "laptop", "--local"]);
    ikit.ok(&["wl", "create", "--env", "dev", "--target", "laptop"]);
    ikit.ok(&["sg", "add", "data", "--services", "redis@7"]);
    let file = ikit.home.path().join("ping.sh");
    let body = "#!/bin/sh\n# ikit:\n#   name: ping\n#   runs_on: target\n#   params:\n#     CTR: service.redis.container\n#     WHO: { value: tester }\necho \"$WHO pings $CTR $*\"\n";
    std::fs::write(&file, body).unwrap();
    let path = file.display().to_string();

    let added = ikit.json(&["script", "add", &path]);
    assert_eq!(added["status"], "added");
    assert_eq!(added["runs_on"], "target");
    assert_eq!(ikit.json(&["script", "add", &path])["status"], "unchanged");
    assert_eq!(ikit.json(&["script", "list"])[0]["name"], "ping");
    assert_eq!(ikit.ok(&["script", "export", "ping"]), body);
    assert!(
        ikit.ok(&["script", "show", "ping", "--body"])
            .contains("CTR")
    );

    let wl = ikit.wl();
    let preview = ikit.json(&["script", "run", "ping", "--dry-run"]);
    assert_eq!(preview["params"][0]["value"], format!("{wl}-redis-1"));
    assert!(
        ikit.json(&["script", "history"])
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Running needs --yes without a terminal.
    assert!(!ikit.run(&["script", "run", "ping"]).status.success());
    let out = ikit.ok(&["script", "run", "ping", "-y", "--", "twice"]);
    assert!(
        out.contains(&format!("tester pings {wl}-redis-1 twice")),
        "{out}"
    );
    let history = ikit.json(&["script", "history", "ping"]);
    assert_eq!(history[0]["result"], "ok");
    assert_eq!(ikit.json(&["wl", "runs"])[0]["action"], "script");

    ikit.ok(&[
        "hook", "add", "greet", "--script", "ping", "--param", "WHO=hook",
    ]);
    assert_eq!(ikit.json(&["hook", "list"])[0]["kind"], "script");
    assert!(!ikit.run(&["script", "rm", "ping", "-y"]).status.success());
    ikit.ok(&["hook", "rm", "greet", "-y"]);
    ikit.ok(&["script", "rm", "ping", "-y"]);
    // Only ikit's built-in scripts are left.
    assert!(
        !ikit
            .json(&["script", "list"])
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "ping")
    );
}

#[test]
fn mcp_http_tokens_and_networks_offline() {
    let ikit = Ikit::new("mcp");
    let out = ikit.run(&["mcp", "serve", "--http", "127.0.0.1:0"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("ikit mcp token create"));

    let created = ikit.json(&["mcp", "token", "create", "agent"]);
    let token = created["token"].as_str().unwrap();
    assert!(token.starts_with("ikit_"));
    let listed = ikit.json(&["mcp", "token", "list"]);
    assert_eq!(listed[0]["name"], "agent");
    assert!(
        !listed.to_string().contains(token),
        "only the hash is listed"
    );

    let out = ikit.run(&["mcp", "serve", "--http", "0.0.0.0:7420"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not allowed"));
    ikit.ok(&["mcp", "token", "rm", "agent"]);
    assert!(!ikit.run(&["mcp", "token", "rm", "agent"]).status.success());

    // Tokens limited to workloads, which must exist.
    let wl = ikit.wl();
    let out = ikit.run(&["mcp", "token", "create", "ci", "--workload", &wl]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("not found"));
    ikit.ok(&["target", "attach", "vm", "laptop", "--local"]);
    ikit.ok(&["wl", "create", "--env", "dev", "--target", "laptop"]);
    let created = ikit.json(&["mcp", "token", "create", "ci", "--workload", &wl]);
    assert_eq!(created["workloads"], serde_json::json!([wl]));
    assert_eq!(
        ikit.json(&["mcp", "token", "list"])[0]["workloads"],
        serde_json::json!([wl])
    );
    let out = ikit.run(&["mcp", "token", "create", "x", "--wl", &wl]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("--workload NAME"));
    let shown = ikit.ok(&["mcp", "install", "claude", "--dry-run", "--workload", &wl]);
    assert!(
        shown.contains(&format!("ikit-{wl} ")) && shown.ends_with(&format!("--workload {wl}\n")),
        "{shown}"
    );
    ikit.ok(&["mcp", "token", "rm", "ci"]);

    assert_eq!(ikit.json(&["net", "zt", "list"]), serde_json::json!([]));
    let out = ikit.run(&[
        "net",
        "zt",
        "create",
        "dev-net",
        "--profile",
        "missing",
        "--no-link",
    ]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("zerotier/missing not found"));
}

fn docker_available() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn docker(args: &[&str]) {
    let out = Command::new("docker").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Deploys redis, detects a stopped container as drift, repairs it and destroys everything.
#[test]
#[ignore = "deploys real containers; run with --ignored"]
fn docker_round_trip() {
    if !docker_available() {
        panic!("docker is not running");
    }
    let ikit = Ikit::new("dock");
    let wl = ikit.wl();
    // Removes containers and volumes even when an assertion fails.
    struct Cleanup<'a>(&'a Ikit);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.run(&["destroy", "--volumes", "--yes"]);
        }
    }
    ikit.ok(&["target", "attach", "vm", "laptop", "--local"]);
    ikit.ok(&["wl", "create", "--env", "dev", "--target", "laptop"]);
    ikit.ok(&["sg", "add", "data", "--services", "redis@7"]);
    let _cleanup = Cleanup(&ikit);

    ikit.ok(&["apply", "--yes"]);
    let status = ikit.json(&["status"]);
    assert_eq!(status["containers"][0]["state"], "running", "{status}");
    ikit.ok(&["status", "--drift"]);

    let container = format!("{wl}-redis-1");
    docker(&["stop", &container]);
    let out = ikit.run(&["-o", "json", "status", "--drift"]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report[0]["items"][0]["kind"], "stopped", "{report}");

    // Nothing changed in the definition, so only --force re-applies.
    assert!(ikit.ok(&["apply", "--yes"]).contains("nothing to apply"));
    ikit.ok(&["apply", "--yes", "--force"]);
    ikit.ok(&["status", "--drift"]);

    ikit.ok(&["destroy", "--volumes", "--yes"]);
    assert!(
        !Path::new(
            &ikit
                .home
                .path()
                .join("orgs")
                .join(&ikit.org)
                .join("deploy")
                .join(&wl)
        )
        .exists()
    );
}
