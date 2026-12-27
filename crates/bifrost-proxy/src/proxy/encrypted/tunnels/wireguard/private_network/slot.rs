//! Shared dynamic holder for the currently active WireGuard private network.
//! Allows non-WireGuard encrypted listeners (HY2, TUIC, Trojan, SS) in both
//! static and managed modes to follow WireGuard enable, port rebind, and disable.
use super::Network;
use parking_lot::RwLock;
use std::sync::Arc;

#[derive(Clone, Default)]
pub(crate) struct NetworkSlot(Arc<RwLock<Option<Arc<Network>>>>);

pub(crate) struct SlotGuard {
    slot: NetworkSlot,
    network: Arc<Network>,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut current = self.slot.0.write();
        if current
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &self.network))
        {
            *current = None;
        }
    }
}

impl NetworkSlot {
    pub(crate) fn current(&self) -> Option<Arc<Network>> {
        self.0.read().clone()
    }

    pub(crate) fn publish(&self, network: Option<Arc<Network>>) -> Option<SlotGuard> {
        *self.0.write() = network.clone();
        network.map(|network| SlotGuard {
            slot: self.clone(),
            network,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_publishes_replaces_without_stale_clobber_and_clears_on_drop() {
        let slot = NetworkSlot::default();
        assert!(slot.current().is_none());
        assert!(slot.publish(None).is_none());
        assert!(slot.current().is_none());

        let first = Network::new(r#"{"rules":[]}"#).unwrap();
        let guard_first = slot.publish(Some(first.clone())).unwrap();
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &first));

        let second = Network::new(r#"{"rules":[]}"#).unwrap();
        let guard_second = slot.publish(Some(second.clone())).unwrap();
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &second));

        // Dropping an older guard after a replacement must not clear the newer network.
        drop(guard_first);
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &second));
        assert_eq!(Arc::strong_count(&first), 1);

        // Dropping the active guard clears the slot and releases the network.
        drop(guard_second);
        assert!(slot.current().is_none());
        assert_eq!(Arc::strong_count(&second), 1);
    }
}
