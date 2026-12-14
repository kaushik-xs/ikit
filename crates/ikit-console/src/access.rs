//! Read-only links for whoever is on call. The console's own token can do everything ikit
//! can; a viewer link can only look: every page, nothing that runs, changes or reveals.
//!
//! Links are made and revoked on `/access`. Only a hash of each is kept, in
//! `~/.ikit-console/viewers.json` (owner-only), so the file can't be used to sign in; a
//! link is shown once, when it's made.
//!
//! `IKIT_CONSOLE_SHARE_ADDR` (e.g. a ZeroTier or Tailscale address of this machine) adds a
//! second listener for teammates. It must be a private address, and only viewer links
//! work there: the console's own token is refused on it.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

/// Who a request is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The console's own token (or sign-in off): everything.
    Owner,
    /// A viewer link: look only.
    Viewer,
}

tokio::task_local! {
    /// The role of the request being handled (set by the guard).
    pub static ROLE: Role;
}

/// Whether the request being handled can only look.
pub fn read_only() -> bool {
    ROLE.try_with(|r| *r == Role::Viewer).unwrap_or(false)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Viewer {
    pub name: String,
    /// sha256 of the token, hex.
    pub hash: String,
    pub created: String,
}

fn file() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
        .join(".ikit-console/viewers.json")
}

pub fn viewers() -> Vec<Viewer> {
    std::fs::read_to_string(file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn store(v: &[Viewer]) -> Result<()> {
    let f = file();
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    crate::manage::write_private(&f, &serde_json::to_string_pretty(v)?)
}

fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The viewer a token belongs to.
pub fn viewer(token: &str) -> Option<String> {
    if token.len() < 16 {
        return None;
    }
    let h = hash(token);
    viewers()
        .into_iter()
        .find(|v| crate::same(&v.hash, &h))
        .map(|v| v.name)
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || " -_.@".contains(c))
}

/// Makes a link for `name`; its token (shown once).
pub fn create(name: &str) -> Result<String> {
    let name = name.trim();
    if !name_ok(name) {
        bail!("name it after who uses it: letters, digits, spaces, - _ . @");
    }
    let mut all = viewers();
    if all.iter().any(|v| v.name == name) {
        bail!("there is a link for {name} already: revoke it first to make a new one");
    }
    let token = format!("v{}", crate::new_token()?);
    all.push(Viewer {
        name: name.into(),
        hash: hash(&token),
        created: chrono::Utc::now().to_rfc3339(),
    });
    store(&all)?;
    Ok(token)
}

pub fn revoke(name: &str) -> Result<()> {
    let mut all = viewers();
    let before = all.len();
    all.retain(|v| v.name != name);
    if all.len() == before {
        bail!("no link for {name}");
    }
    store(&all)
}

/// A private address teammates can reach: RFC 1918, CGNAT (Tailscale, ZeroTier's
/// default ranges are in 10/8), or IPv6 unique-local. Never all interfaces or a public one.
pub fn share_addr_ok(a: &SocketAddr) -> bool {
    match a.ip() {
        IpAddr::V4(ip) => {
            let o = ip.octets();
            ip.is_private() || (o[0] == 100 && (64..128).contains(&o[1]))
        }
        IpAddr::V6(ip) => (ip.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// The share listener's address, if one is set.
pub fn share_addr() -> Result<Option<SocketAddr>> {
    let Ok(s) = std::env::var("IKIT_CONSOLE_SHARE_ADDR") else {
        return Ok(None);
    };
    let a: SocketAddr = s.parse().map_err(|_| {
        anyhow::anyhow!("IKIT_CONSOLE_SHARE_ADDR: HOST:PORT, e.g. 10.147.20.5:7700")
    })?;
    if !share_addr_ok(&a) {
        bail!(
            "IKIT_CONSOLE_SHARE_ADDR must be a private address of this machine (10.x, 172.16-31.x, 192.168.x, 100.64-127.x or fc00::/7), not {}",
            a.ip()
        );
    }
    Ok(Some(a))
}

/// The Access page's data.
pub fn page(port: u16, share: Option<SocketAddr>) -> Json {
    json!({
        "viewers": viewers().iter().map(|v| json!({
            "name": v.name,
            "created": crate::pages::ago(&v.created),
        })).collect::<Vec<_>>(),
        "local": format!("http://127.0.0.1:{port}"),
        "share": share.map(|a| format!("http://{a}")).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_addresses_are_private_only() {
        let ok = |s: &str| share_addr_ok(&s.parse().unwrap());
        assert!(ok("10.147.20.5:7700"));
        assert!(ok("192.168.1.4:7700"));
        assert!(ok("100.101.2.3:7700"));
        assert!(ok("[fd00::1]:7700"));
        assert!(!ok("0.0.0.0:7700"));
        assert!(!ok("8.8.8.8:7700"));
        assert!(!ok("127.0.0.1:7700"));
        assert!(!ok("[::]:7700"));
    }
}
