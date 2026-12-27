//! Local fencing prerequisite for a private-network gateway.
//!
//! No network/backend is implemented here. The authority adapter MUST be
//! authenticated and backed by a durable, strongly consistent lease and
//! snapshot store. It must not issue overlapping leases to different owners,
//! even on restart or partition. A process-local fence cannot guarantee that
//! assertion across gateways by itself. This module is not used by the
//! existing single-listener path until explicitly integrated.
use std::{
    collections::{HashMap, HashSet},
    net::Ipv4Addr,
    sync::Mutex,
    time::Duration,
};

/// UUIDs represented as nonzero u128 values; convert UUIDs at the adapter.
pub(super) type Id = u128;

const MAX_DEVICES: usize = 4096;
const MAX_LEASE_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FenceError {
    InvalidMetadata,
    InvalidSnapshot,
    WrongNetwork,
    WrongGateway,
    StaleSnapshot,
    StaleEpoch,
    ConflictingEpoch,
    ConflictingSnapshot,
    Expired,
    Unavailable,
    Superseded,
    InvalidLease,
    Unhealthy,
}

/// Immutable metadata. Addresses exclude subnet, gateway (first host), and
/// broadcast addresses. The existing implementation uses 10.77.0.0/24.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NetworkMetadata {
    id: Id,
    network: Ipv4Addr,
    prefix: u8,
}
impl NetworkMetadata {
    pub(super) fn new(id: Id, network: Ipv4Addr, prefix: u8) -> Result<Self, FenceError> {
        if id == 0 || !network.is_private() || !(20..=30).contains(&prefix) {
            return Err(FenceError::InvalidMetadata);
        }
        let host_mask = u32::MAX >> prefix;
        if u32::from(network) & host_mask != 0 {
            return Err(FenceError::InvalidMetadata);
        }
        Ok(Self {
            id,
            network,
            prefix,
        })
    }

    fn owns(&self, address: Ipv4Addr) -> bool {
        let host_mask = u32::MAX >> self.prefix;
        let ip = u32::from(address);
        let host = ip & host_mask;
        ip & !host_mask == u32::from(self.network) && (2..host_mask).contains(&host)
    }
}

/// The adapter must compute and verify a canonical, cryptographic fingerprint
/// of the *entire* committed snapshot, including policy/ACL/device bindings.
/// Here it is an opaque commitment, not a signature or hash implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SnapshotVersion {
    pub(super) revision: u64,
    pub(super) fingerprint: [u8; 32],
}
impl SnapshotVersion {
    fn valid(self) -> bool {
        self.revision != 0 && self.fingerprint != [0; 32]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Device {
    pub(super) id: Id,
    pub(super) address: Ipv4Addr,
    pub(super) credential_generation: u64,
    pub(super) enabled: bool,
}

/// Immutable validated metadata, containing no key material. The adapter is
/// responsible for verifying that the fingerprint commits these records.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    network: NetworkMetadata,
    version: SnapshotVersion,
    devices: HashMap<Id, Device>,
}
impl Snapshot {
    pub(super) fn new(
        network: NetworkMetadata,
        version: SnapshotVersion,
        devices: Vec<Device>,
    ) -> Result<Self, FenceError> {
        if !version.valid() || devices.len() > MAX_DEVICES {
            return Err(FenceError::InvalidSnapshot);
        }
        let mut by_id = HashMap::new();
        let mut addresses = HashSet::new();
        for device in devices {
            if device.id == 0
                || device.credential_generation == 0
                || !network.owns(device.address)
                || !addresses.insert(device.address)
                || by_id.insert(device.id, device).is_some()
            {
                return Err(FenceError::InvalidSnapshot);
            }
        }
        Ok(Self {
            network,
            version,
            devices: by_id,
        })
    }

    fn allows(&self, device: DeviceIdentity) -> bool {
        self.devices.get(&device.id).is_some_and(|record| {
            record.enabled
                && record.address == device.address
                && record.credential_generation == device.credential_generation
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DeviceIdentity {
    pub(super) id: Id,
    pub(super) address: Ipv4Addr,
    pub(super) credential_generation: u64,
}

/// Gateway authority is contacted off the packet path. Each request returns
/// current committed ownership/snapshot metadata, or an explicit error.
/// Adapters must enforce response deadlines and authenticate the authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LeaseRequest {
    pub(super) network: Id,
    pub(super) gateway: Id,
    pub(super) local_version: SnapshotVersion,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LeaseGrant {
    pub(super) network: Id,
    pub(super) owner: Id,
    pub(super) epoch: u64,
    pub(super) version: SnapshotVersion,
    /// Remaining validity measured by the authority when granting.
    /// The gateway derives a conservative deadline from request START,
    /// never from receipt, so slow or delayed responses cannot extend it.
    pub(super) valid_for: Duration,
}
pub(super) trait GatewayAuthority {
    fn renew(&self, request: LeaseRequest) -> Result<LeaseGrant, FenceError>;
}

pub(super) trait Clock {
    /// Monotonic local elapsed time, independent of wall-clock timestamp.
    fn now(&self) -> Duration;
}
#[cfg(test)]
pub(super) struct MonotonicClock(std::time::Instant);
#[cfg(test)]
impl Default for MonotonicClock {
    fn default() -> Self {
        Self(std::time::Instant::now())
    }
}
#[cfg(test)]
impl Clock for MonotonicClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

#[derive(Clone, Copy)]
struct Lease {
    epoch: u64,
    version: SnapshotVersion,
    expires_at: Duration,
}

/// An ingress authorization stamp; attach to a queued frame. Final egress
/// must also recheck the ordinary port/protocol ACL and live peer generation.
/// This stamp alone grants neither permission to route nor key possession.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FenceStamp {
    network: Id,
    gateway: Id,
    epoch: u64,
    local_generation: u64,
    version: SnapshotVersion,
    source: DeviceIdentity,
    destination: DeviceIdentity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct MemberStamp {
    network: Id,
    gateway: Id,
    epoch: u64,
    local_generation: u64,
    version: SnapshotVersion,
    member: DeviceIdentity,
}

impl MemberStamp {
    pub(super) fn matches_flow(&self, stamp: &FenceStamp) -> bool {
        self.network == stamp.network
            && self.gateway == stamp.gateway
            && self.epoch == stamp.epoch
            && self.local_generation == stamp.local_generation
            && self.version == stamp.version
            && (self.member == stamp.source || self.member == stamp.destination)
    }
}
#[derive(Default)]
struct State {
    snapshot: Option<Snapshot>,
    required_version: Option<SnapshotVersion>,
    snapshot_conflict: bool,
    highest_epoch: u64,
    epoch_owner: Id,
    epoch_conflict: bool,
    lease: Option<Lease>,
    attempt: u64,
    local_generation: u64,
    exhausted: bool,
    last_now: Duration,
}

impl State {
    fn invalidate(&mut self) {
        if self.lease.take().is_some() {
            if let Some(next) = self.local_generation.checked_add(1) {
                self.local_generation = next;
            } else {
                self.exhausted = true;
            }
        }
    }

    fn next_attempt(&mut self) -> Result<u64, FenceError> {
        let Some(next) = self.attempt.checked_add(1) else {
            self.invalidate();
            return Err(FenceError::Unhealthy);
        };
        self.attempt = next;
        Ok(next)
    }

    fn check_clock(&mut self, now: Duration) -> Result<(), FenceError> {
        if now < self.last_now {
            self.invalidate();
            return Err(FenceError::Unhealthy);
        }
        self.last_now = now;
        Ok(())
    }

    fn observe_version(&mut self, version: SnapshotVersion) -> Result<(), FenceError> {
        if !version.valid() {
            return Err(FenceError::InvalidSnapshot);
        }
        if let Some(previous) = self.required_version {
            if version.revision < previous.revision {
                return Err(FenceError::StaleSnapshot);
            }
            if version.revision == previous.revision {
                if version != previous || self.snapshot_conflict {
                    self.snapshot_conflict = true;
                    return Err(FenceError::ConflictingSnapshot);
                }
                return Ok(());
            }
        }
        self.required_version = Some(version);
        self.snapshot_conflict = false;
        // Even an authoritative newer version cannot be served until its
        // exact snapshot is installed and a fresh lease is accepted.
        self.invalidate();
        Ok(())
    }

    fn observe_owner(&mut self, epoch: u64, owner: Id) -> Result<(), FenceError> {
        if epoch == 0 || owner == 0 {
            return Err(FenceError::InvalidLease);
        }
        if epoch < self.highest_epoch {
            return Err(FenceError::StaleEpoch);
        }
        if epoch == self.highest_epoch {
            if self.epoch_owner != owner || self.epoch_conflict {
                self.epoch_conflict = true;
                return Err(FenceError::ConflictingEpoch);
            }
        } else {
            self.highest_epoch = epoch;
            self.epoch_owner = owner;
            self.epoch_conflict = false;
            self.invalidate();
        }
        Ok(())
    }

    fn live(&mut self, now: Duration) -> Option<Lease> {
        self.check_clock(now).ok()?;
        let lease = self.lease?;
        if self.exhausted
            || now >= lease.expires_at
            || Some(lease.version) != self.required_version
            || lease.epoch != self.highest_epoch
            || self.snapshot_conflict
            || self.epoch_conflict
        {
            self.invalidate();
            return None;
        }
        Some(lease)
    }
}

/// Per-gateway, fail-closed local fence. No blocking authority call under the
/// state lock; packet path checks only the local immutable snapshot/lease.
/// Durable epoch high-water and exclusive lease issuance are still the
/// authority adapter's responsibility across process restarts.
pub(super) struct GatewayFence<C> {
    network: NetworkMetadata,
    gateway: Id,
    max_ttl: Duration,
    clock: C,
    state: Mutex<State>,
    renew_lock: Mutex<()>,
}

impl<C: Clock> GatewayFence<C> {
    pub(super) fn new(
        network: NetworkMetadata,
        gateway: Id,
        max_ttl: Duration,
        clock: C,
    ) -> Result<Self, FenceError> {
        if gateway == 0 || max_ttl.is_zero() || max_ttl > MAX_LEASE_TTL {
            return Err(FenceError::InvalidMetadata);
        }
        Ok(Self {
            network,
            gateway,
            max_ttl,
            clock,
            state: Mutex::new(State::default()),
            renew_lock: Mutex::new(()),
        })
    }

    /// A new committed snapshot invalidates the previous lease, including
    /// queued frames. Equal revisions must not change contents.
    pub(super) fn install(&self, snapshot: Snapshot) -> Result<(), FenceError> {
        let mut state = self.state.lock().map_err(|_| FenceError::Unhealthy)?;
        let result = (|| {
            if snapshot.network != self.network {
                return Err(FenceError::WrongNetwork);
            }
            state.observe_version(snapshot.version)?;
            if let Some(old) = state.snapshot.as_ref() {
                if old.version == snapshot.version && old != &snapshot {
                    state.snapshot_conflict = true;
                    return Err(FenceError::ConflictingSnapshot);
                }
                if old == &snapshot {
                    return Ok(());
                }
            }
            state.next_attempt()?;
            state.invalidate();
            state.snapshot = Some(snapshot);
            Ok(())
        })();
        if result.is_err() {
            // Invalidate any in-flight renewal too; an older successful
            // response must not resurrect a fence after rejection.
            state.invalidate();
            let _ = state.next_attempt();
        }
        result
    }

    /// Call away from the data path. A failed renewal/partition immediately
    /// invalidates local authority. A hanging response cannot extend TTL.
    pub(super) fn refresh(&self, authority: &impl GatewayAuthority) -> Result<(), FenceError> {
        // One in-flight authority operation per gateway. Installation and
        // packet checks never acquire this lock.
        let _serial = self
            .renew_lock
            .try_lock()
            .map_err(|_| FenceError::Superseded)?;
        let (request, started, attempt) = {
            let mut state = self.state.lock().map_err(|_| FenceError::Unhealthy)?;
            let started = self.clock.now();
            state.check_clock(started)?;
            let _ = state.live(started);
            let attempt = state.next_attempt()?;
            let Some(snapshot) = state.snapshot.as_ref() else {
                state.invalidate();
                return Err(FenceError::StaleSnapshot);
            };
            let request = LeaseRequest {
                network: self.network.id,
                gateway: self.gateway,
                local_version: snapshot.version,
            };
            (request, started, attempt)
        };

        // The authority may block or return out of order. Nothing in the
        // packet path waits for this operation.
        let response = authority.renew(request);
        let mut state = self.state.lock().map_err(|_| FenceError::Unhealthy)?;
        if state.attempt != attempt {
            // A superseding trustworthy operation owns the state.
            return Err(FenceError::Superseded);
        }
        let result = (|| {
            let now = self.clock.now();
            state.check_clock(now)?;
            let _ = state.live(now);
            if state.exhausted {
                return Err(FenceError::Unhealthy);
            }
            let grant = response?;
            if grant.network != self.network.id {
                return Err(FenceError::WrongNetwork);
            }
            // Remember authority-observed epochs and revisions, including
            // ownership changes, so later stale responses cannot regress.
            let epoch_result = state.observe_owner(grant.epoch, grant.owner);
            let version_result = state.observe_version(grant.version);
            epoch_result?;
            version_result?;
            if grant.owner != self.gateway {
                return Err(FenceError::WrongGateway);
            }
            if grant.version != request.local_version
                || state.snapshot.as_ref().map(|s| s.version) != Some(grant.version)
            {
                return Err(FenceError::StaleSnapshot);
            }
            if grant.valid_for.is_zero() || grant.valid_for > self.max_ttl {
                return Err(FenceError::InvalidLease);
            }
            let expires_at = started
                .checked_add(grant.valid_for)
                .ok_or(FenceError::InvalidLease)?;
            if now >= expires_at {
                return Err(FenceError::Expired);
            }
            state.lease = Some(Lease {
                epoch: grant.epoch,
                version: grant.version,
                expires_at,
            });
            Ok(())
        })();
        if result.is_err() {
            state.invalidate();
        }
        result
    }

    /// Call on explicit authority/storage-health failure before any future
    /// delivery. Recovery requires a new authoritative refresh.
    pub(super) fn invalidate(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.invalidate();
            let _ = state.next_attempt();
        }
    }

    /// Checks network ownership and exact current source/destination
    /// credentials; the caller must additionally enforce the ACL/port and
    /// authenticated peer-specific session generation.
    pub(super) fn stamp(
        &self,
        source: DeviceIdentity,
        destination: DeviceIdentity,
    ) -> Option<FenceStamp> {
        if source.id == destination.id {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        self.stamp_locked(&mut state, source, destination)
    }

    fn stamp_locked(
        &self,
        state: &mut State,
        source: DeviceIdentity,
        destination: DeviceIdentity,
    ) -> Option<FenceStamp> {
        if source.id == destination.id {
            return None;
        }
        let lease = state.live(self.clock.now())?;
        let snapshot = state.snapshot.as_ref()?;
        if !snapshot.allows(source) || !snapshot.allows(destination) {
            return None;
        }
        Some(FenceStamp {
            network: self.network.id,
            gateway: self.gateway,
            epoch: lease.epoch,
            local_generation: state.local_generation,
            version: lease.version,
            source,
            destination,
        })
    }

    /// Readiness is checked against the live monotonic deadline on every
    /// use, rather than a stale success flag exposed by a renewal worker.
    pub(super) fn ready(&self) -> bool {
        self.state
            .lock()
            .ok()
            .and_then(|mut s| s.live(self.clock.now()))
            .is_some()
    }

    /// Run only a bounded, synchronous nonblocking callback under the same
    /// fence lock as invalidation/renewal. No await, policy re-entry or
    /// recursive fence calls. Callers must bind this stamp to exact bytes
    /// and separately lock/verify live session, ACL and policy revision.
    pub(super) fn with_stamp<R>(
        &self,
        stamp: &FenceStamp,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        if stamp.network != self.network.id || stamp.gateway != self.gateway {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        if self
            .stamp_locked(&mut state, stamp.source, stamp.destination)
            .as_ref()
            != Some(stamp)
        {
            return None;
        }
        Some(action())
    }

    fn member_stamp_locked(
        &self,
        state: &mut State,
        member: DeviceIdentity,
    ) -> Option<MemberStamp> {
        let lease = state.live(self.clock.now())?;
        if !state.snapshot.as_ref()?.allows(member) {
            return None;
        }
        Some(MemberStamp {
            network: self.network.id,
            gateway: self.gateway,
            epoch: lease.epoch,
            local_generation: state.local_generation,
            version: lease.version,
            member,
        })
    }
    pub(super) fn member_stamp(&self, member: DeviceIdentity) -> Option<MemberStamp> {
        let mut state = self.state.lock().ok()?;
        self.member_stamp_locked(&mut state, member)
    }
    pub(super) fn with_member_stamp<R>(
        &self,
        stamp: &MemberStamp,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let mut state = self.state.lock().ok()?;
        if self.member_stamp_locked(&mut state, stamp.member).as_ref() != Some(stamp) {
            return None;
        }
        Some(action())
    }
    /// Authority/member guard for a local private service such as DNS.
    /// The caller must separately authorize and authenticate the requester.
    #[cfg(test)]
    pub(super) fn with_member<R>(
        &self,
        member: DeviceIdentity,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let mut state = self.state.lock().ok()?;
        state.live(self.clock.now())?;
        if !state.snapshot.as_ref()?.allows(member) {
            return None;
        }
        Some(action())
    }

    /// Check immediately before forwarding/encrypting the exact frame.
    /// This does not authorize a substituted tuple; caller binds the stamp
    /// to a packet/flow and retains the independent ACL/peer checks.
    #[cfg(test)]
    pub(super) fn still_allowed(&self, stamp: &FenceStamp) -> bool {
        if stamp.network != self.network.id || stamp.gateway != self.gateway {
            return false;
        }
        self.stamp(stamp.source, stamp.destination).as_ref() == Some(stamp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };

    #[derive(Clone, Default)]
    struct FakeClock(Arc<AtomicU64>);
    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            Duration::from_millis(self.0.load(Ordering::SeqCst))
        }
    }
    impl FakeClock {
        fn advance(&self, millis: u64) {
            self.0.fetch_add(millis, Ordering::SeqCst);
        }
    }
    impl<F> GatewayAuthority for F
    where
        F: Fn(LeaseRequest) -> Result<LeaseGrant, FenceError>,
    {
        fn renew(&self, request: LeaseRequest) -> Result<LeaseGrant, FenceError> {
            self(request)
        }
    }

    const A: DeviceIdentity = DeviceIdentity {
        id: 1,
        address: Ipv4Addr::new(10, 77, 0, 2),
        credential_generation: 1,
    };
    const B: DeviceIdentity = DeviceIdentity {
        id: 2,
        address: Ipv4Addr::new(10, 77, 0, 3),
        credential_generation: 1,
    };
    const GATEWAY: Id = 5;
    const NETWORK: Id = 9;

    fn network() -> NetworkMetadata {
        NetworkMetadata::new(NETWORK, Ipv4Addr::new(10, 77, 0, 0), 24).unwrap()
    }

    fn version(revision: u64) -> SnapshotVersion {
        SnapshotVersion {
            revision,
            fingerprint: [revision as u8; 32],
        }
    }

    fn device(identity: DeviceIdentity, enabled: bool) -> Device {
        Device {
            id: identity.id,
            address: identity.address,
            credential_generation: identity.credential_generation,
            enabled,
        }
    }

    fn snapshot(revision: u64, dest: Device) -> Snapshot {
        Snapshot::new(network(), version(revision), vec![device(A, true), dest]).unwrap()
    }

    fn setup() -> (GatewayFence<FakeClock>, FakeClock) {
        let clock = FakeClock::default();
        let fence =
            GatewayFence::new(network(), GATEWAY, Duration::from_secs(5), clock.clone()).unwrap();
        fence.install(snapshot(1, device(B, true))).unwrap();
        (fence, clock)
    }

    fn grant(epoch: u64, revision: u64, owner: Id) -> LeaseGrant {
        LeaseGrant {
            network: NETWORK,
            owner,
            epoch,
            version: version(revision),
            valid_for: Duration::from_secs(5),
        }
    }

    fn renew(fence: &GatewayFence<FakeClock>, lease: LeaseGrant) -> Result<(), FenceError> {
        fence.refresh(&|_| Ok(lease))
    }

    #[test]
    fn member_stamp_cannot_admit_old_session_after_reacquire() {
        let (fence, clock) = setup();
        assert!(fence.member_stamp(A).is_none());
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        let member = fence.member_stamp(A).unwrap();
        let flow = fence.stamp(A, B).unwrap();
        assert!(member.matches_flow(&flow));
        assert_eq!(fence.with_member_stamp(&member, || 42), Some(42));
        clock.advance(5001);
        assert!(fence
            .with_member_stamp(&member, || panic!("expired session"))
            .is_none());
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        let new_flow = fence.stamp(A, B).unwrap();
        assert!(!member.matches_flow(&new_flow));
        assert!(fence
            .with_member_stamp(&member, || panic!("old session"))
            .is_none());
        let new_member = fence.member_stamp(A).unwrap();
        assert!(new_member.matches_flow(&new_flow));
        assert_eq!(fence.with_member_stamp(&new_member, || 42), Some(42));
        renew(&fence, grant(2, 1, GATEWAY)).unwrap();
        assert!(!new_member.matches_flow(&fence.stamp(A, B).unwrap()));
        assert!(fence
            .with_member_stamp(&new_member, || panic!("old epoch"))
            .is_none());
    }

    #[test]
    fn guarded_callbacks_fail_closed_across_epoch_and_member_changes() {
        let (fence, clock) = setup();
        assert!(!fence.ready());
        assert!(fence.with_member(A, || panic!("unleased member")).is_none());
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        assert!(fence.ready());
        let stamp = fence.stamp(A, B).unwrap();
        assert_eq!(fence.with_stamp(&stamp, || 7), Some(7));
        assert_eq!(fence.with_member(A, || 9), Some(9));
        let invalid = DeviceIdentity {
            credential_generation: 2,
            ..A
        };
        assert!(fence
            .with_member(invalid, || panic!("wrong generation"))
            .is_none());
        clock.advance(5_001);
        assert!(!fence.ready());
        assert!(fence
            .with_stamp(&stamp, || panic!("expired stamp"))
            .is_none());
        assert!(fence.with_member(A, || panic!("expired member")).is_none());
        renew(&fence, grant(2, 1, GATEWAY)).unwrap();
        assert!(fence.ready());
        assert!(fence.with_stamp(&stamp, || panic!("old epoch")).is_none());
    }

    #[test]
    fn immutable_metadata_and_snapshot_validate_no_duplicate_identity_or_ip() {
        assert!(NetworkMetadata::new(0, Ipv4Addr::new(10, 77, 0, 0), 24).is_err());
        assert!(NetworkMetadata::new(1, Ipv4Addr::new(10, 77, 0, 2), 24).is_err());
        assert!(Snapshot::new(
            network(),
            version(1),
            vec![device(A, true), device(A, true)]
        )
        .is_err());
        assert!(Snapshot::new(
            network(),
            version(1),
            vec![
                device(A, true),
                Device {
                    id: B.id,
                    ..device(A, true)
                }
            ]
        )
        .is_err());
        assert!(Snapshot::new(
            network(),
            version(1),
            vec![Device {
                address: Ipv4Addr::new(10, 77, 0, 1),
                ..device(A, true)
            }]
        )
        .is_err());
    }

    #[test]
    fn stale_snapshot_and_epoch_regression_fail_closed() {
        let (fence, _) = setup();
        assert!(fence.stamp(A, B).is_none());
        renew(&fence, grant(7, 1, GATEWAY)).unwrap();
        let old = fence.stamp(A, B).unwrap();
        assert_eq!(
            renew(&fence, grant(8, 2, GATEWAY)),
            Err(FenceError::StaleSnapshot)
        );
        assert!(!fence.still_allowed(&old));
        assert_eq!(
            renew(&fence, grant(7, 1, GATEWAY)),
            Err(FenceError::StaleEpoch)
        );
        assert_eq!(
            fence.install(snapshot(1, device(B, true))),
            Err(FenceError::StaleSnapshot)
        );
        fence.install(snapshot(2, device(B, true))).unwrap();
        assert!(fence.stamp(A, B).is_none());
        assert_eq!(
            renew(&fence, grant(7, 2, GATEWAY)),
            Err(FenceError::StaleEpoch)
        );
        renew(&fence, grant(8, 2, GATEWAY)).unwrap();
        assert!(!fence.still_allowed(&old));
        assert!(fence.stamp(A, B).is_some());
    }

    #[test]
    fn wrong_owner_and_epoch_conflict_require_higher_epoch() {
        let (fence, _) = setup();
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        let old = fence.stamp(A, B).unwrap();
        assert_eq!(
            renew(&fence, grant(2, 1, 77)),
            Err(FenceError::WrongGateway)
        );
        assert!(!fence.still_allowed(&old));
        assert_eq!(
            renew(&fence, grant(2, 1, GATEWAY)),
            Err(FenceError::ConflictingEpoch)
        );
        assert_eq!(
            renew(&fence, grant(1, 1, GATEWAY)),
            Err(FenceError::StaleEpoch)
        );
        renew(&fence, grant(3, 1, GATEWAY)).unwrap();
        assert!(fence.stamp(A, B).is_some());
    }

    #[test]
    fn wrong_network_invalidates_without_observing_other_network_epoch() {
        let (fence, _) = setup();
        renew(&fence, grant(2, 1, GATEWAY)).unwrap();
        assert_eq!(
            renew(
                &fence,
                LeaseGrant {
                    network: 100,
                    ..grant(99, 1, GATEWAY)
                }
            ),
            Err(FenceError::WrongNetwork),
        );
        assert!(fence.stamp(A, B).is_none());
        renew(&fence, grant(2, 1, GATEWAY)).unwrap();
        assert!(fence.stamp(A, B).is_some());
    }

    #[test]
    fn expiry_partition_and_delayed_renewal_never_extend_lease() {
        let (fence, clock) = setup();
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        let old = fence.stamp(A, B).unwrap();
        clock.advance(4999);
        assert!(fence.still_allowed(&old));
        clock.advance(1);
        assert!(!fence.still_allowed(&old));
        renew(&fence, grant(2, 1, GATEWAY)).unwrap();
        let valid = fence.stamp(A, B).unwrap();
        assert_eq!(
            fence.refresh(&|_| Err(FenceError::Unavailable)),
            Err(FenceError::Unavailable)
        );
        assert!(!fence.still_allowed(&valid));
        assert_eq!(
            fence.refresh(&|_| {
                clock.advance(5001);
                Ok(grant(3, 1, GATEWAY))
            }),
            Err(FenceError::Expired)
        );
        assert!(fence.stamp(A, B).is_none());
        renew(&fence, grant(4, 1, GATEWAY)).unwrap();
        assert!(fence.stamp(A, B).is_some());
    }

    #[test]
    fn revocation_rotation_and_address_spoof_invalidate_queued_stamps() {
        let (fence, _) = setup();
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        let old = fence.stamp(A, B).unwrap();
        assert!(fence
            .stamp(
                DeviceIdentity {
                    address: B.address,
                    ..A
                },
                B
            )
            .is_none());
        fence.install(snapshot(2, device(B, false))).unwrap();
        renew(&fence, grant(1, 2, GATEWAY)).unwrap();
        assert!(!fence.still_allowed(&old));
        assert!(fence.stamp(A, B).is_none());
        let rotated = DeviceIdentity {
            credential_generation: 2,
            ..B
        };
        fence.install(snapshot(3, device(rotated, true))).unwrap();
        renew(&fence, grant(1, 3, GATEWAY)).unwrap();
        assert!(fence.stamp(A, B).is_none());
        assert!(fence.stamp(A, rotated).is_some());
        assert!(!fence.still_allowed(&old));
    }

    #[test]
    fn equal_revision_conflicting_snapshot_requires_newer_revision() {
        let (fence, _) = setup();
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        assert_eq!(
            fence.install(snapshot(1, device(B, false))),
            Err(FenceError::ConflictingSnapshot)
        );
        assert!(fence.stamp(A, B).is_none());
        assert_eq!(
            renew(&fence, grant(1, 1, GATEWAY)),
            Err(FenceError::ConflictingSnapshot)
        );
        fence.install(snapshot(2, device(B, true))).unwrap();
        renew(&fence, grant(1, 2, GATEWAY)).unwrap();
        let conflict = LeaseGrant {
            version: SnapshotVersion {
                revision: 2,
                fingerprint: [99; 32],
            },
            ..grant(1, 2, GATEWAY)
        };
        assert_eq!(
            renew(&fence, conflict),
            Err(FenceError::ConflictingSnapshot)
        );
        assert!(fence.stamp(A, B).is_none());
    }

    #[test]
    fn invalidation_or_newer_operation_supersedes_inflight_renewal() {
        let (fence, _) = setup();
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        assert_eq!(
            fence.refresh(&|_| {
                fence.invalidate();
                Ok(grant(1, 1, GATEWAY))
            }),
            Err(FenceError::Superseded)
        );
        assert!(fence.stamp(A, B).is_none());
        assert_eq!(
            fence.refresh(&|_| {
                fence.install(snapshot(2, device(B, false))).unwrap();
                Ok(grant(1, 1, GATEWAY))
            }),
            Err(FenceError::Superseded)
        );
        assert!(fence.stamp(A, B).is_none());
    }

    #[test]
    fn same_epoch_recovery_cannot_resurrect_queued_stamp() {
        let (fence, clock) = setup();
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        let old = fence.stamp(A, B).unwrap();
        clock.advance(5000);
        // No intervening packet observed expiry. Refresh still notices it.
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        assert!(!fence.still_allowed(&old));
        let current = fence.stamp(A, B).unwrap();
        fence.invalidate();
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        assert!(!fence.still_allowed(&current));
        let latest = fence.stamp(A, B).unwrap();
        // A continuous renewal within the same live authority preserves it.
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        assert!(fence.still_allowed(&latest));
    }

    #[test]
    fn monotonic_clock_advances() {
        let clock = MonotonicClock::default();
        let first = clock.now();
        assert!(clock.now() >= first);
    }

    #[test]
    fn invalid_ttl_and_clock_regression_are_closed() {
        let (fence, clock) = setup();
        assert_eq!(
            renew(
                &fence,
                LeaseGrant {
                    valid_for: Duration::ZERO,
                    ..grant(1, 1, GATEWAY)
                }
            ),
            Err(FenceError::InvalidLease)
        );
        assert_eq!(
            renew(
                &fence,
                LeaseGrant {
                    valid_for: Duration::from_secs(6),
                    ..grant(1, 1, GATEWAY)
                }
            ),
            Err(FenceError::InvalidLease)
        );
        renew(&fence, grant(1, 1, GATEWAY)).unwrap();
        clock.advance(1000);
        assert!(fence.stamp(A, B).is_some());
        clock.0.store(0, Ordering::SeqCst);
        assert!(fence.stamp(A, B).is_none());
        assert_eq!(
            renew(&fence, grant(1, 1, GATEWAY)),
            Err(FenceError::Unhealthy)
        );
    }
}
