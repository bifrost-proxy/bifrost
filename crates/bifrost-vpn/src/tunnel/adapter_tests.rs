//! Simulate interface discovery, kernel route installation and a late failure
//! without creating an interface or writing the host routing table.
use super::*;
use std::sync::Mutex;

const SOURCE_IP: Ipv4Addr = Ipv4Addr::new(10, 88, 0, 3);
const MANAGED_IP: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 3);
static EVENTS: Mutex<Vec<bool>> = Mutex::new(Vec::new());

const OFF_SUBNET: u8 = 0;
const LINK_LOST: u8 = 1;
const ROUTE_EXISTS: u8 = 2;
const ON_SUBNET: u8 = 3;

struct Simulated<const MODE: u8>(std::cell::Cell<bool>);
impl<const MODE: u8> Link for Simulated<MODE> {
    async fn read(&self, _: &mut [u8]) -> io::Result<usize> {
        unreachable!()
    }
    async fn write(&self, _: &[u8]) -> io::Result<()> {
        unreachable!()
    }
}
impl<const MODE: u8> Device for Simulated<MODE> {
    fn check_private(ip: Ipv4Addr) -> io::Result<()> {
        ensure_free(ip, std::iter::empty())
    }
    const SOURCE: fn(Ipv4Addr) -> Option<Ipv4Addr> = |_| match MODE {
        LINK_LOST => None,
        ON_SUBNET => Some(MANAGED_IP),
        _ => Some(SOURCE_IP),
    };
    const CHANGE_ROUTE: fn(&str, &str, bool) -> io::Result<()> = |dev, net, add| {
        assert_eq!((dev, net), ("sim0", "10.77.0.0/24"));
        if MODE == ROUTE_EXISTS {
            assert!(add);
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        EVENTS.lock().unwrap().push(add);
        Ok(())
    };
    fn create(_: tun_rs::DeviceBuilder) -> io::Result<Self> {
        Ok(Self(false.into()))
    }
    fn add_private(&self, _: Ipv4Addr) -> io::Result<()> {
        unreachable!()
    }
    fn inspect(&self) -> io::Result<(String, u16, Vec<IpAddr>)> {
        if MODE == LINK_LOST && self.0.replace(true) {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let ip = if MODE == ON_SUBNET {
            MANAGED_IP
        } else {
            SOURCE_IP
        };
        Ok(("sim0".into(), MTU, vec![ip.into()]))
    }
}

#[tokio::test]
async fn route_lifetime_matches_device_and_does_not_delete_foreign_routes() {
    let events = || std::mem::take(&mut *EVENTS.lock().unwrap());
    let (_, _, guard) = adapter_for::<Simulated<OFF_SUBNET>>(SOURCE_IP, false, None, MTU, true)
        .await
        .unwrap();
    assert_eq!(events(), [true]);
    drop(guard);
    assert_eq!(events(), [false]);
    let failure = adapter_for::<Simulated<LINK_LOST>>(SOURCE_IP, true, None, MTU, true).await;
    assert_eq!(failure.err().unwrap().kind(), io::ErrorKind::NotConnected);
    assert_eq!(events(), [true, false]);
    let collision = adapter_for::<Simulated<ROUTE_EXISTS>>(SOURCE_IP, false, None, MTU, true).await;
    assert_eq!(
        collision.err().unwrap().kind(),
        io::ErrorKind::AlreadyExists
    );
    let (_, _, managed) = adapter_for::<Simulated<ON_SUBNET>>(MANAGED_IP, false, None, MTU, true)
        .await
        .unwrap();
    let (_, _, public) = adapter_for::<Simulated<OFF_SUBNET>>(SOURCE_IP, true, None, MTU, false)
        .await
        .unwrap();
    assert!(managed.is_none() && public.is_none() && events().is_empty());
}

#[test]
fn darwin_guard_is_interface_only_and_preserves_configured_ipv6() {
    let mut a = policy::adapters::compile(&serde_json::json!({
        "type": "tun", "address": "172.29.241.1/30", "auto_route": true, "strict_route": true
    }))
    .unwrap()
    .remove(0);
    assert_eq!(
        interface_v6(&a, true).unwrap().to_string(),
        "fd77:bf::2/128"
    );
    assert!(a.v6.is_none());
    assert!(interface_v6(&a, false).is_none());
    a.strict = false;
    assert!(interface_v6(&a, true).is_none());
    a.v6 = Some("fd11::1/126".parse().unwrap());
    a.strict = true;
    assert_eq!(interface_v6(&a, true), a.v6);
}
