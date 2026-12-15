//! A probe that sees when the SDK sent an expired, cached identity.
//!
//! The SDK identity cache keeps an expired identity and serves it again when
//! the credential source fails (static stability). Such an identity carries
//! the `StaticStabilityEligible` marker. The signed request then fails with
//! an expired-token error that looks like a rejected credential. The probe
//! wraps the identity cache and sets a flag when it hands out an expired,
//! marked identity. The caller reads the flag to tell a credential source
//! outage from a real rejection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use aws_credential_types::StaticStabilityEligible;
use aws_smithy_runtime_api::client::identity::{
    Identity, IdentityFuture, ResolveCachedIdentity, SharedIdentityCache, SharedIdentityResolver,
};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::config_bag::ConfigBag;

/// Wraps the SDK identity cache and records a stale marked identity.
#[derive(Debug)]
pub(crate) struct StaleIdentityProbe {
    inner: SharedIdentityCache,
    served_expired: Arc<AtomicBool>,
}

impl StaleIdentityProbe {
    /// Wraps `inner`. The flag starts unset.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(inner: SharedIdentityCache) -> Self {
        Self {
            inner,
            served_expired: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Returns a handle to the flag. It is `true` after the cache served an
    /// expired identity with the `StaticStabilityEligible` marker.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn served_expired(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.served_expired)
    }
}

// The `validate_*` methods keep the defaults. `SharedIdentityCache` forwards
// them only through the sealed `ValidateConfig`. The client components hold
// the real cache, so `Client::from_conf` validates it (spec fact 5).
//
// Check this impl against `ResolveCachedIdentity` at each minor bump of
// `aws-smithy-runtime-api`: a new default method is not forwarded, and no test
// can see that.
impl ResolveCachedIdentity for StaleIdentityProbe {
    fn resolve_cached_identity<'a>(
        &'a self,
        resolver: SharedIdentityResolver,
        runtime_components: &'a RuntimeComponents,
        config_bag: &'a ConfigBag,
    ) -> IdentityFuture<'a> {
        IdentityFuture::new(async move {
            let result = self
                .inner
                .resolve_cached_identity(resolver, runtime_components, config_bag)
                .await;
            if let Ok(identity) = &result {
                if identity.property::<StaticStabilityEligible>().is_some() {
                    if let (Some(expiry), Some(time_source)) =
                        (identity.expiration(), runtime_components.time_source())
                    {
                        if expiry < time_source.now() {
                            self.served_expired.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
            result
        })
    }

    fn invalidate(
        &self,
        rejected: &Identity,
        runtime_components: &RuntimeComponents,
        cfg: &ConfigBag,
    ) {
        self.inner.invalidate(rejected, runtime_components, cfg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use aws_smithy_async::test_util::ManualTimeSource;
    use aws_smithy_async::time::SharedTimeSource;
    use aws_smithy_runtime_api::box_error::BoxError;
    use aws_smithy_runtime_api::client::identity::ResolveIdentity;
    use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;

    fn t0() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_000_000)
    }

    fn identity(expiry: Option<SystemTime>, marked: bool) -> Identity {
        let mut b = Identity::builder().data("token".to_string());
        if let Some(e) = expiry {
            b = b.expiration(e);
        }
        if marked {
            b = b.property(StaticStabilityEligible::default());
        }
        b.build().expect("identity builds")
    }

    /// Returns each queued result in order; the last one repeats.
    #[derive(Debug)]
    struct StubCache {
        results: Mutex<Vec<Result<Identity, String>>>,
        invalidations: Arc<AtomicUsize>,
    }

    impl StubCache {
        fn shared(
            results: Vec<Result<Identity, String>>,
        ) -> (SharedIdentityCache, Arc<AtomicUsize>) {
            let invalidations = Arc::new(AtomicUsize::new(0));
            let cache = SharedIdentityCache::new(StubCache {
                results: Mutex::new(results),
                invalidations: Arc::clone(&invalidations),
            });
            (cache, invalidations)
        }
    }

    impl ResolveCachedIdentity for StubCache {
        fn resolve_cached_identity<'a>(
            &'a self,
            _resolver: SharedIdentityResolver,
            _rc: &'a RuntimeComponents,
            _cb: &'a ConfigBag,
        ) -> IdentityFuture<'a> {
            let mut q = self.results.lock().unwrap();
            let next = if q.len() > 1 {
                q.remove(0)
            } else {
                q[0].clone()
            };
            IdentityFuture::ready(next.map_err(BoxError::from))
        }

        fn invalidate(&self, _: &Identity, _: &RuntimeComponents, _: &ConfigBag) {
            self.invalidations.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Debug)]
    struct NoResolver;
    impl ResolveIdentity for NoResolver {
        fn resolve_identity<'a>(
            &'a self,
            _: &'a RuntimeComponents,
            _: &'a ConfigBag,
        ) -> IdentityFuture<'a> {
            IdentityFuture::ready(Err("unused".into()))
        }
    }

    fn components(with_time: bool) -> RuntimeComponents {
        let b = RuntimeComponentsBuilder::for_tests();
        let b = if with_time {
            b.with_time_source(Some(ManualTimeSource::new(t0())))
        } else {
            b.with_time_source(None::<SharedTimeSource>)
        };
        b.build().expect("components build")
    }

    async fn resolve(
        probe: &StaleIdentityProbe,
        rc: &RuntimeComponents,
    ) -> Result<Identity, BoxError> {
        probe
            .resolve_cached_identity(
                SharedIdentityResolver::new(NoResolver),
                rc,
                &ConfigBag::base(),
            )
            .await
    }

    fn secs(d: i64) -> SystemTime {
        if d >= 0 {
            t0() + Duration::from_secs(d as u64)
        } else {
            t0() - Duration::from_secs((-d) as u64)
        }
    }

    async fn flag_after(expiry: Option<SystemTime>, marked: bool, with_time: bool) -> bool {
        let (cache, _) = StubCache::shared(vec![Ok(identity(expiry, marked))]);
        let probe = StaleIdentityProbe::new(cache);
        resolve(&probe, &components(with_time))
            .await
            .expect("resolves");
        probe.served_expired().load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn marked_and_expired_sets_the_flag() {
        let (cache, _) = StubCache::shared(vec![Ok(identity(Some(secs(-1)), true))]);
        let probe = StaleIdentityProbe::new(cache);
        let got = resolve(&probe, &components(true)).await.expect("resolves");
        assert!(probe.served_expired().load(Ordering::SeqCst));
        assert_eq!(got.expiration(), Some(secs(-1)));
    }

    #[tokio::test]
    async fn unmarked_and_expired_does_not_set_the_flag() {
        assert!(!flag_after(Some(secs(-1)), false, true).await);
    }

    #[tokio::test]
    async fn marked_and_valid_does_not_set_the_flag() {
        assert!(!flag_after(Some(secs(1)), true, true).await);
    }

    #[tokio::test]
    async fn marked_without_expiry_does_not_set_the_flag() {
        assert!(!flag_after(None, true, true).await);
    }

    #[tokio::test]
    async fn without_a_time_source_the_flag_stays_unset() {
        assert!(!flag_after(Some(secs(-1)), true, false).await);
    }

    #[tokio::test]
    async fn an_inner_error_passes_through() {
        let (cache, _) = StubCache::shared(vec![Err("boom".to_string())]);
        let probe = StaleIdentityProbe::new(cache);
        let err = resolve(&probe, &components(true))
            .await
            .expect_err("errors");
        assert_eq!(err.to_string(), "boom");
        assert!(!probe.served_expired().load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn invalidate_reaches_the_inner_cache() {
        let (cache, count) = StubCache::shared(vec![Ok(identity(None, false))]);
        let probe = StaleIdentityProbe::new(cache);
        probe.invalidate(
            &identity(None, false),
            &components(true),
            &ConfigBag::base(),
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_flag_stays_set() {
        let (cache, _) = StubCache::shared(vec![
            Ok(identity(Some(secs(-1)), true)),
            Ok(identity(Some(secs(1)), true)),
        ]);
        let probe = StaleIdentityProbe::new(cache);
        let rc = components(true);
        resolve(&probe, &rc).await.expect("first");
        resolve(&probe, &rc).await.expect("second");
        assert!(probe.served_expired().load(Ordering::SeqCst));
    }
}
