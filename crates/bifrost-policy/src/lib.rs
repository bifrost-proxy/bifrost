pub mod client_trust_tracker;
pub mod ip_tls_pending;
pub mod policy;

use std::sync::Arc;

pub use client_trust_tracker::{
    classify_tls_accept_error, ClientTlsTrustTracker, ClientTrustEvent, ClientTrustStatus,
    ClientTrustSummary, DomainFailureSummary, TlsAcceptFailureReason,
};
pub use ip_tls_pending::{IpTlsPendingManager, PendingIpTls, PendingIpTlsEvent};
pub use policy::{
    compile, devices, profile_sync, serve, Action, Assignment, Binding, Center, Decision, Document,
    Feed, Group, Node, NodeTls, Override, Plan, Reservation, Route, Set, TuicRuleFeed, View,
    UPSTREAM_NODE_SCHEMES,
};

pub type SharedClientTrustTracker = Arc<ClientTlsTrustTracker>;
pub type SharedIpTlsPendingManager = Arc<IpTlsPendingManager>;
