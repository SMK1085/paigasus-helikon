//! A probe that sees when the SDK sent an expired, cached identity.
//!
//! The SDK identity cache keeps an expired identity and serves it again when
//! the credential source fails (static stability). Such an identity carries
//! the `StaticStabilityEligible` marker. The signed request then fails with
//! an expired-token error that looks like a rejected credential. The probe
//! wraps the identity cache and keeps a flag. The flag tells whether the last
//! identity that the probe handed out was expired and marked. The SDK resolves
//! one identity for each attempt, so this is the identity of the last request.
//! The caller reads the flag to tell a credential source outage from a real
//! rejection.
//!
//! When the service rejects such an identity, the SDK calls `invalidate`. The
//! probe then records the identity in [`RejectedCredentials`], which one model
//! handle and its clones share. While the inner cache gives the same identity,
//! the probe returns [`RejectedCredentialsError`], and the SDK sends no
//! request. The probe always calls the inner cache first, so the cache can ask
//! the credential source again.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use aws_credential_types::{Credentials, StaticStabilityEligible};
use aws_smithy_runtime_api::client::identity::{
    Identity, IdentityFuture, ResolveCachedIdentity, SharedIdentityCache, SharedIdentityResolver,
};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::config_bag::ConfigBag;

/// The last expired credential that the service rejected.
///
/// It holds the access key ID and the expiry of one credential. It holds no
/// secret key and no session token.
#[derive(Default)]
pub(crate) struct RejectedCredentials {
    entry: Mutex<Option<(String, SystemTime)>>,
}

impl RejectedCredentials {
    /// A poisoned lock gives the inner value. Each write is one assignment, so
    /// the value is always complete.
    fn entry(&self) -> MutexGuard<'_, Option<(String, SystemTime)>> {
        self.entry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stores the credential of `identity`. Returns `true` when the entry is
    /// new. An identity that holds no `Credentials` is not stored.
    fn record(&self, identity: &Identity, expiry: SystemTime) -> bool {
        let Some(credentials) = identity.data::<Credentials>() else {
            return false;
        };
        let new = Some((credentials.access_key_id().to_owned(), expiry));
        let mut entry = self.entry();
        if *entry == new {
            return false;
        }
        *entry = new;
        true
    }

    /// Returns `true` when `identity` and `expiry` are the recorded credential.
    fn matches(&self, identity: &Identity, expiry: SystemTime) -> bool {
        let Some(credentials) = identity.data::<Credentials>() else {
            return false;
        };
        self.entry()
            .as_ref()
            .is_some_and(|(key, at)| key == credentials.access_key_id() && *at == expiry)
    }
}

// Manual, so that the output never shows the access key ID.
impl fmt::Debug for RejectedCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RejectedCredentials")
            .field("rejected", &self.entry().is_some())
            .finish()
    }
}

/// The probe did not give the identity to the SDK, so no request was sent.
#[derive(Debug, thiserror::Error)]
#[error("bedrock: the request was not sent. Bedrock already rejected the cached credentials as expired, and the credential cache has no new ones yet")]
pub(crate) struct RejectedCredentialsError;

/// The expiry of a marked identity that is expired (`expiry <= now`, as in the
/// SDK), else `None`.
fn marked_expiry_in_the_past(identity: &Identity, rc: &RuntimeComponents) -> Option<SystemTime> {
    identity.property::<StaticStabilityEligible>()?;
    let expiry = identity.expiration()?;
    let now = rc.time_source()?.now();
    (expiry <= now).then_some(expiry)
}

/// Wraps the SDK identity cache, records a stale marked identity, and refuses a
/// rejected one.
#[derive(Debug)]
pub(crate) struct StaleIdentityProbe {
    inner: SharedIdentityCache,
    served_expired: Arc<AtomicBool>,
    rejected: Arc<RejectedCredentials>,
}

impl StaleIdentityProbe {
    /// Wraps `inner`. The flag starts unset. `rejected` is the record of the
    /// model handle.
    pub(crate) fn new(inner: SharedIdentityCache, rejected: Arc<RejectedCredentials>) -> Self {
        Self {
            inner,
            served_expired: Arc::new(AtomicBool::new(false)),
            rejected,
        }
    }

    /// Returns a handle to the flag. It is `true` when the last identity that
    /// the probe gave to the SDK was expired and had the
    /// `StaticStabilityEligible` marker. An error does not change it.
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
                let stale_expiry = marked_expiry_in_the_past(identity, runtime_components);
                if stale_expiry.is_some_and(|expiry| self.rejected.matches(identity, expiry)) {
                    return Err(RejectedCredentialsError.into());
                }
                // A later attempt can get a different identity, so each one
                // writes the flag.
                self.served_expired
                    .store(stale_expiry.is_some(), Ordering::SeqCst);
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
        if let Some(expiry) = marked_expiry_in_the_past(rejected, runtime_components) {
            if self.rejected.record(rejected, expiry) {
                tracing::warn!(
                    target: "paigasus::bedrock::credentials",
                    "Bedrock rejected the expired cached credentials; this handle does not send them again"
                );
            }
        }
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

    fn keyed(key: &str, expiry: Option<SystemTime>, marked: bool) -> Identity {
        let creds = Credentials::new(key, "secret", Some("token".into()), expiry, "test");
        let mut b = Identity::builder().data(creds);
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
        resolves: Arc<AtomicUsize>,
    }

    impl StubCache {
        fn shared(
            results: Vec<Result<Identity, String>>,
        ) -> (SharedIdentityCache, Arc<AtomicUsize>) {
            let (cache, invalidations, _) = Self::counted(results);
            (cache, invalidations)
        }

        /// Also returns the counter of resolve calls.
        fn counted(
            results: Vec<Result<Identity, String>>,
        ) -> (SharedIdentityCache, Arc<AtomicUsize>, Arc<AtomicUsize>) {
            let invalidations = Arc::new(AtomicUsize::new(0));
            let resolves = Arc::new(AtomicUsize::new(0));
            let cache = SharedIdentityCache::new(StubCache {
                results: Mutex::new(results),
                invalidations: Arc::clone(&invalidations),
                resolves: Arc::clone(&resolves),
            });
            (cache, invalidations, resolves)
        }
    }

    impl ResolveCachedIdentity for StubCache {
        fn resolve_cached_identity<'a>(
            &'a self,
            _resolver: SharedIdentityResolver,
            _rc: &'a RuntimeComponents,
            _cb: &'a ConfigBag,
        ) -> IdentityFuture<'a> {
            self.resolves.fetch_add(1, Ordering::SeqCst);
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
        let probe = StaleIdentityProbe::new(cache, Arc::default());
        resolve(&probe, &components(with_time))
            .await
            .expect("resolves");
        probe.served_expired().load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn marked_and_expired_sets_the_flag() {
        let (cache, _) = StubCache::shared(vec![Ok(identity(Some(secs(-1)), true))]);
        let probe = StaleIdentityProbe::new(cache, Arc::default());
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
        let probe = StaleIdentityProbe::new(cache, Arc::default());
        let err = resolve(&probe, &components(true))
            .await
            .expect_err("errors");
        assert_eq!(err.to_string(), "boom");
        assert!(!probe.served_expired().load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn invalidate_reaches_the_inner_cache() {
        let (cache, count) = StubCache::shared(vec![Ok(identity(None, false))]);
        let probe = StaleIdentityProbe::new(cache, Arc::default());
        probe.invalidate(
            &identity(None, false),
            &components(true),
            &ConfigBag::base(),
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // A probe that records the identity also calls the inner cache.
        probe.invalidate(
            &keyed("AKIDA", Some(secs(-1)), true),
            &components(true),
            &ConfigBag::base(),
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_later_identity_clears_the_flag() {
        let later = [
            ("unmarked and expired", identity(Some(secs(-1)), false)),
            ("unmarked without an expiry", identity(None, false)),
            ("marked and valid", identity(Some(secs(1)), true)),
        ];
        let rc = components(true);
        for (case, second) in later {
            // A new probe for each case, so that each one starts with a set flag.
            let (cache, _) =
                StubCache::shared(vec![Ok(identity(Some(secs(-1)), true)), Ok(second)]);
            let probe = StaleIdentityProbe::new(cache, Arc::default());
            let flag = probe.served_expired();
            resolve(&probe, &rc).await.expect("first");
            assert!(flag.load(Ordering::SeqCst), "{case}: after the first");
            resolve(&probe, &rc).await.expect("second");
            assert!(!flag.load(Ordering::SeqCst), "{case}: after the second");
        }
    }

    #[tokio::test]
    async fn a_later_stale_identity_sets_the_flag() {
        let (cache, _) = StubCache::shared(vec![
            Ok(identity(None, false)),
            Ok(identity(Some(secs(-1)), true)),
        ]);
        let probe = StaleIdentityProbe::new(cache, Arc::default());
        let flag = probe.served_expired();
        let rc = components(true);
        resolve(&probe, &rc).await.expect("first");
        assert!(!flag.load(Ordering::SeqCst));
        resolve(&probe, &rc).await.expect("second");
        assert!(flag.load(Ordering::SeqCst));
    }

    // ── the record of a rejected credential (SMA-948) ────────────────────────

    /// A probe on a cache that always returns `cached`.
    fn probe_with(cached: Identity, record: &Arc<RejectedCredentials>) -> StaleIdentityProbe {
        let (cache, _) = StubCache::shared(vec![Ok(cached)]);
        StaleIdentityProbe::new(cache, Arc::clone(record))
    }

    fn reject(probe: &StaleIdentityProbe, id: &Identity, rc: &RuntimeComponents) {
        probe.invalidate(id, rc, &ConfigBag::base());
    }

    async fn refused(probe: &StaleIdentityProbe, rc: &RuntimeComponents) -> bool {
        match resolve(probe, rc).await {
            Ok(_) => false,
            Err(e) => {
                assert!(
                    e.downcast_ref::<RejectedCredentialsError>().is_some(),
                    "{e}"
                );
                true
            }
        }
    }

    /// A time source that is after each expiry that the tests use.
    fn later_components() -> RuntimeComponents {
        RuntimeComponentsBuilder::for_tests()
            .with_time_source(Some(ManualTimeSource::new(secs(100))))
            .build()
            .expect("components build")
    }

    #[tokio::test]
    async fn a_rejected_expired_key_is_refused() {
        let id = keyed("AKIDA", Some(secs(-1)), true);
        let (cache, _, resolves) = StubCache::counted(vec![Ok(id.clone())]);
        let probe = StaleIdentityProbe::new(cache, Arc::default());
        let rc = components(true);
        reject(&probe, &id, &rc);
        assert!(refused(&probe, &rc).await);
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_refusal_does_not_set_the_flag() {
        let id = keyed("AKIDA", Some(secs(-1)), true);
        let record = Arc::default();
        let rc = components(true);
        reject(&probe_with(id.clone(), &record), &id, &rc);
        let second = probe_with(id, &record);
        assert!(refused(&second, &rc).await);
        assert!(!second.served_expired().load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn an_unmarked_key_is_not_recorded() {
        // The resolve gives a marked identity, so only the record can permit it.
        let probe = probe_with(keyed("AKIDA", Some(secs(-1)), true), &Arc::default());
        let rc = components(true);
        reject(&probe, &keyed("AKIDA", Some(secs(-1)), false), &rc);
        assert!(!refused(&probe, &rc).await);
    }

    #[tokio::test]
    async fn a_valid_key_is_not_recorded() {
        // The resolve occurs after the expiry, so only the record can permit it.
        let id = keyed("AKIDA", Some(secs(1)), true);
        let probe = probe_with(id.clone(), &Arc::default());
        reject(&probe, &id, &components(true));
        assert!(!refused(&probe, &later_components()).await);
    }

    #[tokio::test]
    async fn the_same_key_with_a_new_expiry_is_permitted() {
        let probe = probe_with(keyed("AKIDA", Some(secs(-1)), true), &Arc::default());
        let rc = components(true);
        reject(&probe, &keyed("AKIDA", Some(secs(-2)), true), &rc);
        assert!(!refused(&probe, &rc).await);
    }

    #[tokio::test]
    async fn a_different_key_is_permitted() {
        let probe = probe_with(keyed("AKIDB", Some(secs(-1)), true), &Arc::default());
        let rc = components(true);
        reject(&probe, &keyed("AKIDA", Some(secs(-1)), true), &rc);
        assert!(!refused(&probe, &rc).await);
    }

    #[tokio::test]
    async fn a_second_rejected_key_replaces_the_first() {
        let a = keyed("AKIDA", Some(secs(-1)), true);
        let b = keyed("AKIDB", Some(secs(-1)), true);
        let record = Arc::default();
        let rc = components(true);
        let probe_a = probe_with(a.clone(), &record);
        let probe_b = probe_with(b.clone(), &record);
        reject(&probe_a, &a, &rc);
        reject(&probe_a, &b, &rc);
        assert!(refused(&probe_b, &rc).await);
        assert!(!refused(&probe_a, &rc).await);
    }

    #[tokio::test]
    async fn an_identity_without_credentials_is_not_recorded() {
        let id = identity(Some(secs(-1)), true);
        let record = Arc::default();
        let probe = probe_with(id.clone(), &record);
        let rc = components(true);
        reject(&probe, &id, &rc);
        assert!(!refused(&probe, &rc).await);
        assert!(!record.record(&id, secs(-1)));
        assert!(!record.matches(&id, secs(-1)));
    }

    #[tokio::test]
    async fn without_a_time_source_nothing_is_recorded() {
        let id = keyed("AKIDA", Some(secs(-1)), true);
        let probe = probe_with(id.clone(), &Arc::default());
        reject(&probe, &id, &components(false));
        assert!(!refused(&probe, &components(true)).await);
    }

    #[tokio::test]
    async fn expiry_equal_to_now_is_expired() {
        let id = keyed("AKIDA", Some(t0()), true);
        let probe = probe_with(id.clone(), &Arc::default());
        let rc = components(true);
        reject(&probe, &id, &rc);
        assert!(refused(&probe, &rc).await);
    }

    #[test]
    fn the_record_says_when_the_entry_is_new() {
        let record = RejectedCredentials::default();
        let id = keyed("AKIDA", Some(secs(-1)), true);
        assert!(record.record(&id, secs(-1)));
        assert!(!record.record(&id, secs(-1)));
        assert!(record.record(&id, secs(-2)));
    }

    #[test]
    fn the_debug_output_has_no_key() {
        let record = RejectedCredentials::default();
        record.record(&keyed("AKIDA", Some(secs(-1)), true), secs(-1));
        let text = format!("{record:?}");
        assert!(!text.contains("AKIDA"), "{text}");
    }
}
