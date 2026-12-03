//! Opening a workload to browsers: its browser-facing ports (`public: true` in the
//! registry: a UI, its API, a realtime socket) and those of the workloads it links to are
//! published on one address, each on a free host port from `ports.range` that then stays.
//! Env vars that read `service:<name>.public_url` follow on the next apply; a value set by
//! hand on one of them is cleared, so it can't point somewhere else.

use ikit_core::PortRequest;
use ikit_core::registry::Protocol;
use ikit_provider::compose::browser_url;
use serde::Serialize;

use crate::{App, Result};

/// One browser-facing port of a service, and where browsers reach it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenedPort {
    pub workload: String,
    pub service: String,
    pub container: u16,
    /// `None` while it isn't published.
    pub url: Option<String>,
}

impl App {
    /// Where the browser-facing ports of `workload` and the workloads it links to are
    /// reached, published or not.
    pub async fn workload_open_status(&self, workload: &str) -> Result<Vec<OpenedPort>> {
        let mut out = Vec::new();
        for wl in self.open_scope(workload).await? {
            for svc in self.services_list(&wl).await? {
                let (_, version) = self.service_show(&wl, &svc.name).await?;
                for port in version.spec.ports.iter().filter(|p| p.public) {
                    let url = svc
                        .publish
                        .iter()
                        .find(|p| p.container == port.container)
                        .map(|p| browser_url(p.bind.as_deref(), p.host));
                    out.push(OpenedPort {
                        workload: wl.clone(),
                        service: svc.name.clone(),
                        container: port.container,
                        url,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Publishes every browser-facing port of `workload` and the workloads it links to
    /// on `bind` (default `127.0.0.1`: this machine only), each on a free port; ports
    /// already published stay where they are. Takes effect on the next apply.
    pub async fn workload_open(
        &self,
        workload: &str,
        bind: Option<&str>,
    ) -> Result<Vec<OpenedPort>> {
        let bind = bind.filter(|b| !b.trim().is_empty()).unwrap_or("127.0.0.1");
        for wl in self.open_scope(workload).await? {
            for svc in self.services_list(&wl).await? {
                let (_, version) = self.service_show(&wl, &svc.name).await?;
                let wanted: Vec<PortRequest> = version
                    .spec
                    .ports
                    .iter()
                    .filter(|p| p.public)
                    .filter(|p| !svc.publish.iter().any(|x| x.container == p.container))
                    .map(|p| PortRequest {
                        bind: Some(bind.to_owned()),
                        host: None,
                        container: p.container,
                        udp: p.protocol == Protocol::Udp,
                    })
                    .collect();
                if !wanted.is_empty() {
                    self.service_publish(&wl, &svc.name, wanted, &[]).await?;
                }
                // A URL set by hand would hide where it is now: let it follow.
                let stale: Vec<String> = version
                    .spec
                    .env
                    .iter()
                    .filter(|e| {
                        e.from
                            .as_deref()
                            .is_some_and(|f| f.ends_with(".public_url"))
                    })
                    .filter(|e| svc.env.contains_key(&e.name))
                    .map(|e| e.name.clone())
                    .collect();
                if !stale.is_empty() {
                    let edit = crate::ServiceEdit {
                        unset: stale,
                        ..Default::default()
                    };
                    self.service_edit(&wl, &svc.name, edit).await?;
                }
            }
        }
        self.workload_open_status(workload).await
    }

    /// `workload` and the workloads it links to (an app's platform).
    async fn open_scope(&self, workload: &str) -> Result<Vec<String>> {
        let mut all = vec![workload.to_owned()];
        all.extend(self.workload_links(workload).await?.links_to);
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ikit_core::registry::{Port, Protocol};
    use ikit_core::{Category, Connection};

    use crate::testing::app;
    use crate::{ServiceRequest, VersionChanges};

    const WL: &str = "dev-wl-acme-00001";

    #[tokio::test]
    async fn opens_public_ports_on_this_machine_and_keeps_them() {
        let (_dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        // redis stands in for a UI: its port faces browsers.
        let entry = app.registry_show("redis").await.unwrap();
        let version = entry.versions.last().unwrap().version.clone();
        let changes = VersionChanges {
            ports: vec![Port {
                container: 6379,
                name: Some("redis".into()),
                protocol: Protocol::Tcp,
                public: true,
            }],
            ..Default::default()
        };
        app.registry_version_update("redis", &version, changes)
            .await
            .unwrap();
        app.services_add(
            WL,
            vec![ServiceRequest {
                name: None,
                registry: "redis".into(),
                constraint: "*".parse().unwrap(),
                group: Category::Data,
                env: BTreeMap::new(),
                backends: Vec::new(),
            }],
        )
        .await
        .unwrap();

        let before = app.workload_open_status(WL).await.unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].url, None, "not published yet");

        let opened = app.workload_open(WL, None).await.unwrap();
        let url = opened[0].url.clone().expect("published");
        assert!(url.starts_with("http://localhost:"), "{url}");
        let (svc, _) = app.service_show(WL, "redis").await.unwrap();
        assert_eq!(svc.publish[0].bind.as_deref(), Some("127.0.0.1"));

        // Opening again changes nothing.
        let again = app.workload_open(WL, Some("10.0.0.5")).await.unwrap();
        assert_eq!(again[0].url.as_deref(), Some(url.as_str()));
    }
}
