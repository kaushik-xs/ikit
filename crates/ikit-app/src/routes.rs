//! Routes: domains (and path prefixes) that the target's reverse proxy sends to a service
//! port, which is published on the host's loopback address at an upstream port ikit picks.
//! Redirects send a domain elsewhere. Automatic routes follow a workload's services.

use std::collections::BTreeMap;

use ikit_core::config::default_port_name;
use ikit_core::edge::{
    check_snippet, expand_host_template, is_hostname, parse_redirect_target, parse_route_path,
    parse_upstream_url,
};
use ikit_core::{
    AutoRoutes, Category, Connection, PublishedPort, Redirect, Route, RouteBackend, RouteOrigin,
    ServiceInstance, ServiceSpec, TlsMode, Workload,
};
use ikit_state::{NewRedirect, NewRoute};
use serde::Serialize;

use crate::ports::ClaimScope;
use crate::{App, AppError, Result};

/// What `ikit route add` asks for: a service port, a folder of static files
/// (`static_dir`) or an address (`to`).
#[derive(Debug, Clone, Default)]
pub struct RouteRequest {
    /// Empty for a static or address route.
    pub service: String,
    /// A container port number or a registry port name; default: the port named `http`,
    /// else the service's first TCP port.
    pub port: Option<String>,
    /// Default: the org's host template.
    pub host: Option<String>,
    pub path: Option<String>,
    /// Default: the org's `edge.default_tls`.
    pub tls: Option<TlsMode>,
    /// Serve the files of this folder (on the machine running ikit) instead of a service.
    pub static_dir: Option<std::path::PathBuf>,
    /// With `static_dir`: send requests for missing files to `index.html`.
    pub spa: bool,
    /// Proxy to this address instead of a service: a port, `host:port` or a URL.
    pub to: Option<String>,
    /// With `path`: pass the prefix on instead of stripping it (apps under a base path).
    pub keep_prefix: bool,
}

/// A workload's routes, redirects and automatic-route settings.
#[derive(Debug, Clone, Serialize)]
pub struct RouteList {
    pub workload: String,
    pub target: String,
    pub routes: Vec<Route>,
    pub redirects: Vec<Redirect>,
    pub auto: Option<AutoRoutes>,
}

impl App {
    pub async fn route_list(&self, workload: &str) -> Result<RouteList> {
        let wl = self.workload_get(workload).await?;
        Ok(RouteList {
            routes: self.store.edge().routes(wl.id).await?,
            redirects: self.store.edge().redirects(wl.id).await?,
            auto: self.store.edge().auto_routes(wl.id).await?,
            workload: wl.name,
            target: wl.target,
        })
    }

    /// Routes a domain (and optional path prefix) to a service port. Takes effect on the
    /// next apply.
    pub async fn route_add(&self, workload: &str, req: RouteRequest) -> Result<Route> {
        if req.static_dir.is_some() || req.to.is_some() {
            return self.route_add_other(workload, req).await;
        }
        if req.spa {
            return Err(AppError::Invalid("--spa needs --static <folder>".into()));
        }
        let wl = self.workload_get(workload).await?;
        let services = self.store.workloads().services(wl.id).await?;
        let service = services
            .iter()
            .find(|s| s.name == req.service)
            .ok_or_else(|| {
                AppError::NotFound(format!("service `{}` in {workload}", req.service))
            })?;
        let spec = self.instance_spec(service).await?;
        let port = route_port(service, &spec, req.port.as_deref())?;
        let config = self.config()?;
        let host = match req.host {
            Some(h) => parse_host(&h)?,
            None => self.template_host(&wl, &service.name)?,
        };
        let path = req
            .path
            .as_deref()
            .map(parse_route_path)
            .transpose()
            .map_err(AppError::Invalid)?
            .flatten();
        if req.keep_prefix && path.is_none() {
            return Err(AppError::Invalid("--keep-prefix needs --path".into()));
        }
        let tls = req.tls.unwrap_or(config.edge.default_tls);
        self.check_host_free(&wl, &host, Some(tls)).await?;
        let upstream_port = self.upstream_port(&wl, &service.name, port).await?;
        let new = NewRoute {
            service: &service.name,
            port,
            host: &host,
            path: path.as_deref(),
            tls,
            upstream_port,
            origin: RouteOrigin::Manual,
            backend: &RouteBackend::Service,
            snippet: None,
            keep_prefix: req.keep_prefix,
        };
        let route = self.insert_manual_route(&wl, new).await?;
        self.share_port_claims(&wl.target).await;
        Ok(route)
    }

    /// A route to a folder of static files or to an address; it needs `--host`.
    async fn route_add_other(&self, workload: &str, req: RouteRequest) -> Result<Route> {
        let wl = self.workload_get(workload).await?;
        if !req.service.is_empty() || req.port.is_some() {
            return Err(AppError::Invalid(
                "a route goes to a service, --static or --to; pick one".into(),
            ));
        }
        let backend = match (req.static_dir, req.to) {
            (Some(_), Some(_)) => {
                return Err(AppError::Invalid("pick one of --static and --to".into()));
            }
            (Some(dir), None) => {
                let abs = std::fs::canonicalize(&dir).map_err(|e| {
                    AppError::Invalid(format!("the static folder {}: {e}", dir.display()))
                })?;
                if !abs.is_dir() {
                    return Err(AppError::Invalid(format!(
                        "{} is not a folder",
                        abs.display()
                    )));
                }
                let source = abs.to_str().ok_or_else(|| {
                    AppError::Invalid(format!("{} is not a UTF-8 path", abs.display()))
                })?;
                RouteBackend::Static {
                    source: source.to_owned(),
                    spa: req.spa,
                }
            }
            (None, Some(to)) => {
                if req.spa {
                    return Err(AppError::Invalid("--spa needs --static <folder>".into()));
                }
                RouteBackend::Address {
                    url: parse_upstream_url(&to).map_err(AppError::Invalid)?,
                }
            }
            (None, None) => unreachable!("checked by route_add"),
        };
        let host = parse_host(req.host.as_deref().ok_or_else(|| {
            AppError::Invalid(format!("a {} route needs --host <domain>", backend.kind()))
        })?)?;
        let path = req
            .path
            .as_deref()
            .map(parse_route_path)
            .transpose()
            .map_err(AppError::Invalid)?
            .flatten();
        if req.keep_prefix && path.is_none() {
            return Err(AppError::Invalid("--keep-prefix needs --path".into()));
        }
        let tls = req.tls.unwrap_or(self.config()?.edge.default_tls);
        self.check_host_free(&wl, &host, Some(tls)).await?;
        let new = NewRoute {
            service: "",
            port: 0,
            host: &host,
            path: path.as_deref(),
            tls,
            upstream_port: 0,
            origin: RouteOrigin::Manual,
            backend: &backend,
            snippet: None,
            keep_prefix: req.keep_prefix,
        };
        self.insert_manual_route(&wl, new).await
    }

    /// Inserts a manual route; it replaces the automatic one for the same host and path.
    async fn insert_manual_route(&self, wl: &Workload, new: NewRoute<'_>) -> Result<Route> {
        let path = new.path.map(str::to_owned);
        let existing = self.store.edge().routes(wl.id).await?;
        if existing
            .iter()
            .any(|r| r.origin == RouteOrigin::Auto && r.host == new.host && r.path == path)
        {
            self.store
                .edge()
                .delete_route(wl.id, new.host, path.as_deref())
                .await?;
        }
        Ok(self.store.edge().insert_route(wl.id, new).await?)
    }

    /// Sets extra proxy directives for a route (`host` or `host/path`), written into its
    /// block as they are; `None` removes them. Takes effect on the next apply.
    pub async fn route_set_snippet(
        &self,
        workload: &str,
        key: &str,
        snippet: Option<&str>,
    ) -> Result<Route> {
        let wl = self.workload_get(workload).await?;
        let route = self.find_route(&wl, key).await?;
        let snippet = snippet
            .map(check_snippet)
            .transpose()
            .map_err(AppError::Invalid)?;
        self.store
            .edge()
            .set_route_snippet(
                wl.id,
                &route.host,
                route.path.as_deref(),
                snippet.as_deref(),
            )
            .await?;
        self.find_route(&wl, key).await
    }

    async fn find_route(&self, wl: &Workload, key: &str) -> Result<Route> {
        self.store
            .edge()
            .routes(wl.id)
            .await?
            .into_iter()
            .find(|r| r.key() == key.trim_end_matches('/'))
            .ok_or_else(|| AppError::NotFound(format!("route {key} in {}", wl.name)))
    }

    /// Removes a route by `host` or `host/path`. An automatic route is not added back.
    pub async fn route_remove(&self, workload: &str, key: &str) -> Result<Route> {
        let wl = self.workload_get(workload).await?;
        let route = self.find_route(&wl, key).await?;
        self.store
            .edge()
            .delete_route(wl.id, &route.host, route.path.as_deref())
            .await?;
        if route.origin == RouteOrigin::Auto
            && let Some(mut auto) = self.store.edge().auto_routes(wl.id).await?
            && !auto.excluded.contains(&route.service)
        {
            auto.excluded.push(route.service.clone());
            self.store
                .edge()
                .set_auto_routes(wl.id, Some(&auto))
                .await?;
        }
        self.share_port_claims(&wl.target).await;
        Ok(route)
    }

    /// Redirects `host` to `to`, keeping the request path.
    pub async fn redirect_add(
        &self,
        workload: &str,
        host: &str,
        to: &str,
        permanent: bool,
        tls: Option<TlsMode>,
    ) -> Result<Redirect> {
        let wl = self.workload_get(workload).await?;
        let host = host.to_ascii_lowercase();
        if !is_hostname(&host) {
            return Err(AppError::Invalid(format!("`{host}` is not a domain name")));
        }
        let to = parse_redirect_target(to).map_err(AppError::Invalid)?;
        let tls = tls.unwrap_or(self.config()?.edge.default_tls);
        self.check_host_free(&wl, &host, None).await?;
        let new = NewRedirect {
            host: &host,
            to: &to,
            permanent,
            tls,
        };
        Ok(self.store.edge().insert_redirect(wl.id, new).await?)
    }

    pub async fn redirect_remove(&self, workload: &str, host: &str) -> Result<()> {
        let wl = self.workload_get(workload).await?;
        if !self.store.edge().delete_redirect(wl.id, host).await? {
            return Err(AppError::NotFound(format!("redirect {host} in {workload}")));
        }
        Ok(())
    }

    /// Turns automatic routes on (or changes their groups and port name) and adds them now.
    /// Needs `edge.base_domain` in the org config.
    pub async fn route_auto_on(
        &self,
        workload: &str,
        groups: Vec<Category>,
        port_name: Option<String>,
    ) -> Result<RouteList> {
        let wl = self.workload_get(workload).await?;
        if self.config()?.edge.base_domain.is_none() {
            return Err(AppError::Invalid(format!(
                "automatic routes need a base domain: set `edge.base_domain` in {}",
                self.org.config_file().display()
            )));
        }
        if groups.is_empty() {
            return Err(AppError::Invalid("pick at least one group".into()));
        }
        let excluded = self
            .store
            .edge()
            .auto_routes(wl.id)
            .await?
            .map(|a| a.excluded)
            .unwrap_or_default();
        let auto = AutoRoutes {
            groups,
            port_name: port_name.unwrap_or_else(default_port_name),
            excluded,
        };
        self.store
            .edge()
            .set_auto_routes(wl.id, Some(&auto))
            .await?;
        self.sync_auto_routes(workload).await?;
        self.route_list(workload).await
    }

    /// Turns automatic routes off and removes them; manual routes stay.
    pub async fn route_auto_off(&self, workload: &str) -> Result<RouteList> {
        let wl = self.workload_get(workload).await?;
        for r in self.store.edge().routes(wl.id).await? {
            if r.origin == RouteOrigin::Auto {
                self.store
                    .edge()
                    .delete_route(wl.id, &r.host, r.path.as_deref())
                    .await?;
            }
        }
        self.store.edge().set_auto_routes(wl.id, None).await?;
        self.share_port_claims(&wl.target).await;
        self.route_list(workload).await
    }

    /// Brings automatic routes in step with the workload's services: one per service in
    /// the chosen groups with a port named `port_name`, unless it has a manual route on
    /// that port or its auto route was removed by hand. Returns the hosts it could not add.
    pub(crate) async fn sync_auto_routes(&self, workload: &str) -> Result<Vec<String>> {
        let wl = self.workload_get(workload).await?;
        let Some(auto) = self.store.edge().auto_routes(wl.id).await? else {
            return Ok(vec![]);
        };
        if self.config()?.edge.base_domain.is_none() {
            return Ok(vec![]);
        }
        let services = self.store.workloads().services(wl.id).await?;
        let mut wanted: BTreeMap<String, u16> = BTreeMap::new();
        for s in services
            .iter()
            .filter(|s| auto.groups.contains(&s.group) && !auto.excluded.contains(&s.name))
        {
            let spec = self.instance_spec(s).await?;
            if let Some(p) = spec
                .ports
                .iter()
                .find(|p| p.name.as_deref() == Some(auto.port_name.as_str()))
            {
                wanted.insert(s.name.clone(), p.container);
            }
        }
        let routes = self.store.edge().routes(wl.id).await?;
        let mut changed = false;
        for r in routes.iter().filter(|r| r.origin == RouteOrigin::Auto) {
            if wanted.get(&r.service) != Some(&r.port) {
                self.store
                    .edge()
                    .delete_route(wl.id, &r.host, r.path.as_deref())
                    .await?;
                changed = true;
            }
        }
        let mut skipped = Vec::new();
        for (service, port) in wanted {
            if routes
                .iter()
                .any(|r| r.service == service && r.port == port)
            {
                continue;
            }
            let host = match self.template_host(&wl, &service) {
                Ok(h) => h,
                Err(e) => {
                    skipped.push(e.to_string());
                    continue;
                }
            };
            let tls = self.config()?.edge.default_tls;
            if let Err(e) = self.check_host_free(&wl, &host, Some(tls)).await {
                skipped.push(e.to_string());
                continue;
            }
            let upstream_port = self.upstream_port(&wl, &service, port).await?;
            let new = NewRoute {
                service: &service,
                port,
                host: &host,
                path: None,
                tls,
                upstream_port,
                origin: RouteOrigin::Auto,
                backend: &RouteBackend::Service,
                snippet: None,
                keep_prefix: false,
            };
            match self.store.edge().insert_route(wl.id, new).await {
                Ok(_) => changed = true,
                Err(e) => skipped.push(e.to_string()),
            }
        }
        if changed {
            self.share_port_claims(&wl.target).await;
        }
        Ok(skipped)
    }

    /// Runs [`App::sync_auto_routes`] after a service change; problems only warn.
    pub(crate) async fn after_services_changed(&self, workload: &str) {
        // Scripts that attach themselves follow the services too (auto_hooks).
        match self.sync_auto_hooks(workload).await {
            Ok(c) => {
                for line in c.lines() {
                    tracing::info!("{workload}: {line}");
                }
            }
            Err(e) => tracing::warn!("attaching hooks to {workload}: {e}"),
        }
        match self.sync_auto_routes(workload).await {
            Ok(skipped) => {
                for s in skipped {
                    tracing::warn!("automatic route not added: {s}");
                }
            }
            Err(e) => tracing::warn!("updating automatic routes of {workload}: {e}"),
        }
    }

    /// Routes and redirects of a removed service go with it.
    pub(crate) async fn remove_service_routes(
        &self,
        wl: &Workload,
        names: &[String],
    ) -> Result<()> {
        for n in names {
            self.store.edge().delete_service_routes(wl.id, n).await?;
        }
        Ok(())
    }

    /// The URLs each service answers on, first route first.
    pub async fn route_urls(&self, workload: &str) -> Result<BTreeMap<String, Vec<String>>> {
        let wl = self.workload_get(workload).await?;
        let mut urls: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for r in self.store.edge().routes(wl.id).await? {
            if r.is_service() {
                urls.entry(r.service.clone()).or_default().push(r.url());
            }
        }
        Ok(urls)
    }

    /// The domains the workload's routes answer on, sorted.
    pub(crate) async fn route_hosts(&self, workload: &str) -> Result<Vec<String>> {
        let wl = self.workload_get(workload).await?;
        let mut hosts: Vec<String> = self
            .store
            .edge()
            .routes(wl.id)
            .await?
            .into_iter()
            .map(|r| r.host)
            .collect();
        hosts.sort();
        hosts.dedup();
        Ok(hosts)
    }

    /// The loopback publishes routes need, per service.
    pub(crate) async fn route_publishes(
        &self,
        wl: &Workload,
    ) -> Result<BTreeMap<String, Vec<PublishedPort>>> {
        let mut out: BTreeMap<String, Vec<PublishedPort>> = BTreeMap::new();
        for r in self.store.edge().routes(wl.id).await? {
            if !r.is_service() {
                continue;
            }
            let ports = out.entry(r.service.clone()).or_default();
            if !ports.iter().any(|p| p.host == r.upstream_port) {
                ports.push(PublishedPort {
                    bind: Some("127.0.0.1".into()),
                    host: r.upstream_port,
                    container: r.port,
                    udp: false,
                    auto: false,
                });
            }
        }
        Ok(out)
    }

    async fn instance_spec(&self, s: &ServiceInstance) -> Result<ServiceSpec> {
        let entry = self
            .store
            .registry()
            .get(&s.registry_service)
            .await?
            .ok_or_else(|| {
                AppError::NotFound(format!("registry service `{}`", s.registry_service))
            })?;
        Ok(entry
            .versions
            .into_iter()
            .find(|v| v.id == s.version_id)
            .map(|v| v.spec)
            .unwrap_or_default())
    }

    /// The org's host template filled in for `service` of `wl`.
    fn template_host(&self, wl: &Workload, service: &str) -> Result<String> {
        let config = self.config()?;
        let base = config.edge.base_domain.as_deref().ok_or_else(|| {
            AppError::Invalid(format!(
                "pass --host, or set `edge.base_domain` in {} to derive one",
                self.org.config_file().display()
            ))
        })?;
        expand_host_template(
            &config.edge.host_template,
            &[
                ("service", service),
                ("workload", &wl.name),
                ("env", &wl.env),
                ("org", &self.org.name),
                ("base_domain", base),
            ],
        )
        .map_err(AppError::Invalid)
    }

    /// Refuses a host another workload of this org on the same target routes or redirects,
    /// one this workload redirects, or (for a route) one it routes with another TLS mode.
    /// Other orgs' hosts are checked against the target's site files at plan time.
    async fn check_host_free(&self, wl: &Workload, host: &str, tls: Option<TlsMode>) -> Result<()> {
        let workloads: BTreeMap<String, String> = self
            .workload_list(None)
            .await?
            .into_iter()
            .map(|w| (w.name, w.target))
            .collect();
        let same_target = |name: &str| workloads.get(name) == Some(&wl.target);
        for (owner, r) in self.store.edge().all_routes().await? {
            if r.host != host {
                continue;
            }
            if owner != wl.name && same_target(&owner) {
                return Err(AppError::InUse {
                    what: host.to_owned(),
                    by: vec![format!("a route of {owner} on `{}`", wl.target)],
                });
            }
            match tls {
                None if owner == wl.name => {
                    return Err(AppError::AlreadyExists(format!(
                        "route on {host} in {} (remove it before redirecting the domain)",
                        wl.name
                    )));
                }
                Some(t) if owner == wl.name && r.tls != t => {
                    return Err(AppError::Invalid(format!(
                        "{} uses tls {}; routes on one domain share a TLS mode",
                        r.key(),
                        r.tls
                    )));
                }
                _ => {}
            }
        }
        for (owner, r) in self.store.edge().all_redirects().await? {
            if r.host == host && (owner == wl.name || same_target(&owner)) {
                return Err(AppError::InUse {
                    what: host.to_owned(),
                    by: vec![format!("a redirect of {owner}")],
                });
            }
        }
        // Caddy refuses one host defined twice, so a hand-written site would fail apply.
        let t = self.target_show(&wl.target).await?;
        if self.config()?.ports.probe && !matches!(t.connection, Connection::K8s { .. }) {
            match self.edge_probe(&wl.target).await {
                Ok(p) if p.hand_written_hosts().contains(host) => {
                    return Err(AppError::InUse {
                        what: host.to_owned(),
                        by: vec![format!(
                            "a site in the hand-written Caddy config on `{}` ({} or a file it \
                             imports); remove it there first, or use another domain",
                            wl.target,
                            ikit_provider::edge::CADDY_MAIN_CONFIG,
                        )],
                    });
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(
                    "could not read the reverse proxy on `{}` to check {host}: {e}",
                    wl.target
                ),
            }
        }
        Ok(())
    }

    /// The loopback port for `service`'s container `port`: the one an existing route of it
    /// already uses, or the first free one in the org's range. Free is decided by
    /// [`App::host_ports`]: not published or routed by any of this org's workloads on the
    /// target, not used by another org's site on the target's proxy, and not reserved.
    async fn upstream_port(&self, wl: &Workload, service: &str, port: u16) -> Result<u16> {
        let routes = self.store.edge().all_routes().await?;
        if let Some((_, r)) = routes
            .iter()
            .find(|(w, r)| *w == wl.name && r.service == service && r.port == port)
        {
            return Ok(r.upstream_port);
        }
        let scope = ClaimScope {
            probe: true,
            ..ClaimScope::default()
        };
        let ports = self.host_ports(&wl.target, scope).await?;
        for note in &ports.notes {
            tracing::warn!("{note}");
        }
        let [first, last] = self.config()?.edge.upstream_ports;
        let range = ikit_core::PortRange::new(first, last);
        ports.first_free(range, false).ok_or_else(|| {
            AppError::Invalid(format!(
                "no free upstream port in {first}-{last} on `{}`; widen `edge.upstream_ports`",
                wl.target
            ))
        })
    }
}

/// A lowercase domain name; wildcards are refused.
fn parse_host(host: &str) -> Result<String> {
    let h = host.to_ascii_lowercase();
    if !is_hostname(&h) {
        return Err(AppError::Invalid(format!(
            "`{h}` is not a domain name (wildcards are not supported)"
        )));
    }
    Ok(h)
}

/// The container port a route goes to: a number, a registry port name, or by default the
/// port named `http`, else the first TCP port.
fn route_port(service: &ServiceInstance, spec: &ServiceSpec, port: Option<&str>) -> Result<u16> {
    let tcp = || {
        spec.ports
            .iter()
            .filter(|p| p.protocol == ikit_core::registry::Protocol::Tcp)
    };
    match port {
        Some(p) => match p.parse::<u16>() {
            Ok(n) if n > 0 => Ok(n),
            _ => tcp()
                .find(|q| q.name.as_deref() == Some(p))
                .map(|q| q.container)
                .ok_or_else(|| {
                    AppError::Invalid(format!("`{}` has no TCP port named {p}", service.name))
                }),
        },
        None => tcp()
            .find(|q| q.name.as_deref() == Some("http"))
            .or_else(|| tcp().next())
            .map(|q| q.container)
            .ok_or_else(|| {
                AppError::Invalid(format!(
                    "`{}` declares no TCP ports; pass --port <container port>",
                    service.name
                ))
            }),
    }
}
