//! Expose: a service on a domain through the target's reverse proxy, in one step. It checks
//! the proxy is there (ikit never installs it unasked: `ikit target edge install`), checks
//! the domain's DNS points at the target, picks the port that faces browsers (the registry's
//! `http` port, else the first), adds the route, and later reports each domain's health
//! (DNS, HTTPS answering). The Caddyfile is written, checked and reloaded on apply; an
//! invalid one keeps the previous site.

use ikit_core::Route;
use ikit_core::edge::parse_route_path;
use ikit_state::NewRoute;
use serde::Serialize;

use crate::{App, AppError, Result, RouteRequest};

/// Where a domain stands.
#[derive(Debug, Clone, Serialize)]
pub struct DomainCheck {
    pub domain: String,
    pub target: String,
    /// The addresses the domain resolves to now.
    pub points_to: Vec<String>,
    /// The address it should point to, when known.
    pub expected: Option<String>,
    pub dns_ok: bool,
    /// Whether the target has a reverse proxy for this org.
    pub proxy: bool,
    /// What to do before it works, in order.
    pub todo: Vec<String>,
}

/// A route's health: DNS, and whether HTTPS answers.
#[derive(Debug, Clone, Serialize)]
pub struct RouteHealth {
    pub host: String,
    pub path: Option<String>,
    pub service: String,
    pub dns_ok: bool,
    /// The HTTP status, or why there was none.
    pub https: String,
    pub ok: bool,
}

impl App {
    /// Whether `domain` can serve `workload`: its proxy, and its DNS.
    pub async fn expose_check(&self, workload: &str, domain: &str) -> Result<DomainCheck> {
        if !ikit_core::edge::is_hostname(domain) {
            return Err(AppError::Invalid(format!(
                "`{domain}` is not a domain name, e.g. app.acme.com"
            )));
        }
        let wl = self.workload_get(workload).await?;
        let target = self.target_show(&wl.target).await?;
        let host = self.up_probe(&wl.target).await.ok();
        let found = crate::up::resolve(domain).await;
        let ours = |ip: &std::net::Ipv4Addr| {
            host.as_ref().is_some_and(|h| {
                Some(*ip) == h.address || Some(*ip) == h.public_ip || h.local_ips.contains(ip)
            })
        };
        let dns_ok = found.iter().any(ours);
        let expected = host
            .as_ref()
            .and_then(|h| h.address)
            .map(|ip| ip.to_string());
        let mut todo = Vec::new();
        let listed = target.edge.is_none() && self.edge_listing_org(&wl.target).await.is_some();
        if target.edge.is_none() && !listed {
            todo.push(format!(
                "set up the reverse proxy on `{0}` (ikit doesn't install it unasked): `ikit target edge install {0}`, Install Caddy in the console, or your own tooling",
                wl.target
            ));
        }
        if !dns_ok {
            todo.push(match (&expected, found.is_empty()) {
                (Some(ip), true) => format!("DNS: add an A record {domain} -> {ip}"),
                (Some(ip), false) => format!(
                    "DNS: {domain} points to {}, not to {} ({ip}); change its A record",
                    found
                        .iter()
                        .map(|i| i.to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                    wl.target
                ),
                (None, _) => format!("DNS: point {domain} to {}", wl.target),
            });
        }
        Ok(DomainCheck {
            domain: domain.to_owned(),
            target: wl.target,
            points_to: found.iter().map(|i| i.to_string()).collect(),
            expected,
            dns_ok,
            proxy: target.edge.is_some() || listed,
            todo,
        })
    }

    /// Routes `domain` (and `path`) to `service`'s browser port, or `port`. Refuses without
    /// a reverse proxy on the target; a domain whose DNS isn't there yet is routed anyway
    /// (the certificate follows once it is), with the check saying so. Takes effect on apply.
    ///
    /// Exposing again replaces the workload's route on the same domain and path (returned
    /// third), so re-running expose is how a route is moved to another service or port. If
    /// the new route can't be added, the old one is put back. A route of another workload
    /// on the same target is still refused.
    pub async fn expose(
        &self,
        workload: &str,
        service: &str,
        domain: &str,
        port: Option<String>,
        path: Option<String>,
        keep_prefix: bool,
    ) -> Result<(Route, DomainCheck, Option<Route>)> {
        let check = self.expose_check(workload, domain).await?;
        if !check.proxy {
            return Err(AppError::Invalid(check.todo[0].clone()));
        }
        let wl = self.workload_get(workload).await?;
        if self.target_show(&wl.target).await?.edge.is_none()
            && let Some(kind) = self.edge_listing_org(&wl.target).await
        {
            // The host's proxy already lists this org (an org deleted and made again under
            // the same name): record it, as `target edge install` would; nothing on the host
            // changes.
            self.edge_install(
                &wl.target,
                crate::EdgeInstallRequest {
                    kind,
                    email: None,
                    ca: ikit_core::edge::AcmeCa::Production,
                    version: None,
                    exclusive: false,
                    open_firewall: false,
                },
            )
            .await?;
            tracing::info!(
                "the reverse proxy on `{}` already lists org {}; recorded it",
                wl.target,
                self.org.name
            );
        }
        let host = domain.to_ascii_lowercase();
        let key_path = path
            .as_deref()
            .map(parse_route_path)
            .transpose()
            .map_err(AppError::Invalid)?
            .flatten();
        let replaced = self
            .store
            .edge()
            .routes(wl.id)
            .await?
            .into_iter()
            .find(|r| r.host == host && r.path == key_path);
        if let Some(old) = &replaced {
            self.store
                .edge()
                .delete_route(wl.id, &old.host, old.path.as_deref())
                .await?;
        }
        let added = self
            .route_add(
                workload,
                RouteRequest {
                    service: service.to_owned(),
                    port,
                    host: Some(domain.to_owned()),
                    path,
                    tls: None,
                    static_dir: None,
                    spa: false,
                    to: None,
                    keep_prefix,
                },
            )
            .await;
        match added {
            Ok(route) => Ok((route, check, replaced)),
            Err(e) => {
                if let Some(old) = &replaced {
                    // Put the old route back as it was; the error that matters is `e`.
                    let restore = NewRoute {
                        service: &old.service,
                        port: old.port,
                        host: &old.host,
                        path: old.path.as_deref(),
                        tls: old.tls,
                        upstream_port: old.upstream_port,
                        origin: old.origin,
                        backend: &old.backend,
                        snippet: old.snippet.as_deref(),
                        keep_prefix: old.keep_prefix,
                    };
                    if let Err(re) = self.store.edge().insert_route(wl.id, restore).await {
                        tracing::warn!("could not restore route {}: {re}", old.key());
                    }
                }
                Err(e)
            }
        }
    }

    /// Each route's health: whether its DNS points at the target and HTTPS answers.
    pub async fn route_health(&self, workload: &str) -> Result<Vec<RouteHealth>> {
        let list = self.route_list(workload).await?;
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| AppError::Invalid(e.to_string()))?;
        let mut out = Vec::new();
        for r in &list.routes {
            let check = self.expose_check(workload, &r.host).await?;
            let url = format!("https://{}{}", r.host, r.path.as_deref().unwrap_or("/"));
            let (https, ok) = match client.get(&url).send().await {
                Ok(res) => {
                    let code = res.status();
                    (code.to_string(), !code.is_server_error())
                }
                Err(e) => (format!("no answer ({})", short_error(&e)), false),
            };
            out.push(RouteHealth {
                host: r.host.clone(),
                path: r.path.clone(),
                service: r.service.clone(),
                dns_ok: check.dns_ok,
                https,
                ok: ok && check.dns_ok,
            });
        }
        Ok(out)
    }
}

fn short_error(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "can't connect, or the certificate isn't valid yet"
    } else {
        "request failed"
    }
}

#[cfg(test)]
mod tests {
    use ikit_core::Connection;

    use crate::testing::app;

    #[tokio::test]
    async fn needs_a_proxy_and_says_what_dns_wants() {
        let (_dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let wl = "dev-wl-acme-00001";
        let check = app.expose_check(wl, "app.example.invalid").await.unwrap();
        assert!(!check.proxy && !check.dns_ok);
        assert!(check.todo[0].contains("edge install"), "{:?}", check.todo);
        assert!(
            check.todo.iter().any(|t| t.starts_with("DNS")),
            "{:?}",
            check.todo
        );
        let e = app
            .expose(wl, "web", "app.example.invalid", None, None, false)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("doesn't install it unasked"), "{e}");
        assert!(app.expose_check(wl, "not a domain").await.is_err());
    }
}
