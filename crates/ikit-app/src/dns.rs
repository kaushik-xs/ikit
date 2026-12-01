//! DNS A records in Route 53, with the org's AWS profile. ikit only ever adds a record for a
//! name that has none; it never changes or removes one.

use aws_sdk_route53::types::{
    Change, ChangeAction, ChangeBatch, ResourceRecord, ResourceRecordSet, RrType,
};
use ikit_core::{Backend, BackendOptions, ProfileKind, ResourceApi, ResourceProvider};

use crate::{App, AppError, Result};

/// The longest zone that `host` is in.
fn zone_for<'a>(zones: &'a [(String, String)], host: &str) -> Option<&'a (String, String)> {
    zones
        .iter()
        .filter(|(_, name)| {
            let name = name.trim_end_matches('.');
            host == name || host.strip_suffix(name).is_some_and(|h| h.ends_with('.'))
        })
        .max_by_key(|(_, name)| name.len())
}

impl App {
    async fn route53(&self) -> Result<aws_sdk_route53::Client> {
        let profiles = self.profile_list(Some(ProfileKind::Aws)).await?;
        let [profile] = profiles.as_slice() else {
            return Err(AppError::Invalid(format!(
                "the org has {} aws profiles; one is needed to add DNS records",
                profiles.len()
            )));
        };
        // Only used to read the profile's keys the way backends do.
        let like_backend = Backend {
            id: 0,
            name: "dns".into(),
            api: ResourceApi::S3,
            provider: ResourceProvider::Aws,
            profile: Some(profile.name.clone()),
            options: BackendOptions::default(),
            created_at: chrono::Utc::now(),
        };
        let access = self.backend_access(&like_backend).await?;
        let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new(access.region));
        if let Some(k) = access.keys {
            loader = loader.credentials_provider(aws_sdk_s3::config::Credentials::new(
                k.access_key_id,
                k.secret_access_key,
                k.session_token,
                None,
                "ikit",
            ));
        }
        Ok(aws_sdk_route53::Client::new(&loader.load().await))
    }

    /// The public Route 53 zone for `host` the profile can see, as (id, name). Any failure
    /// (no profile, no permission) is `None`: the record is then the user's to add.
    pub(crate) async fn dns_zone(&self, host: &str) -> Option<(String, String)> {
        let client = match self.route53().await {
            Ok(c) => c,
            Err(e) => {
                tracing::info!("no Route 53 access: {e}");
                return None;
            }
        };
        let mut zones = Vec::new();
        let mut pages = client.list_hosted_zones().into_paginator().send();
        while let Some(page) = pages.next().await {
            match page {
                Ok(p) => zones.extend(
                    p.hosted_zones()
                        .iter()
                        .filter(|z| !z.config().is_some_and(|c| c.private_zone()))
                        .map(|z| (z.id().to_owned(), z.name().to_owned())),
                ),
                Err(e) => {
                    let e = aws_sdk_s3::error::DisplayErrorContext(e).to_string();
                    tracing::info!("cannot list Route 53 zones: {e}");
                    return None;
                }
            }
        }
        zone_for(&zones, host).cloned()
    }

    /// Adds `host A ip`. `Create` fails if the name already has an A record.
    pub(crate) async fn dns_add(&self, zone_id: &str, host: &str, ip: &str) -> Result<()> {
        let built = |e: aws_sdk_route53::error::BuildError| AppError::Invalid(e.to_string());
        let record = ResourceRecordSet::builder()
            .name(host)
            .r#type(RrType::A)
            .ttl(300)
            .resource_records(ResourceRecord::builder().value(ip).build().map_err(built)?)
            .build()
            .map_err(built)?;
        let change = Change::builder()
            .action(ChangeAction::Create)
            .resource_record_set(record)
            .build()
            .map_err(built)?;
        let batch = ChangeBatch::builder()
            .comment("added by ikit up")
            .changes(change)
            .build()
            .map_err(built)?;
        self.route53()
            .await?
            .change_resource_record_sets()
            .hosted_zone_id(zone_id)
            .change_batch(batch)
            .send()
            .await
            .map_err(|e| {
                AppError::Invalid(format!(
                    "adding the DNS record {host} A {ip} in Route 53: {}",
                    aws_sdk_s3::error::DisplayErrorContext(e)
                ))
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_longest_zone() {
        let zones = [("1", "acme.dev."), ("2", "qa.acme.dev."), ("3", "me.dev.")]
            .map(|(i, n)| (i.to_owned(), n.to_owned()));
        assert_eq!(zone_for(&zones, "ui.qa.acme.dev").unwrap().0, "2");
        assert_eq!(zone_for(&zones, "ui.acme.dev").unwrap().0, "1");
        assert!(zone_for(&zones, "xacme.dev.org").is_none());
        assert!(zone_for(&zones, "notacme.dev").is_none());
    }
}
