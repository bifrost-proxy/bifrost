//! Strict routes own the missing family and any platform-specific DNS guard.
use crate::policy::adapters::Adapter;
use std::io;

pub(super) struct Guard {
    #[cfg(windows)]
    _session: windows::Session,
}
pub(super) fn install(dev: &str, plan: Option<&Adapter>) -> io::Result<Option<Guard>> {
    let Some(adapter) = plan.filter(|a| a.strict) else {
        return Ok(None);
    };
    if dev.is_empty()
        || (adapter.v6.is_none() && !adapter.routes.iter().any(|n| n.network().is_ipv6()))
    {
        return Err(io::Error::other("Missing strict TUN family guard"));
    }
    Ok(Some(Guard {
        #[cfg(windows)]
        _session: windows::Session::block_external_dns(dev)?,
    }))
}
#[cfg(windows)]
mod windows {
    //! A dynamic WFP session removes both filters even on process termination.
    use std::{
        io,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::HANDLE,
        NetworkManagement::{
            IpHelper::ConvertInterfaceAliasToLuid, Ndis::NET_LUID_LH, WindowsFilteringPlatform::*,
        },
        System::Rpc::RPC_C_AUTHN_WINNT,
    };

    pub(super) struct Session(HANDLE);
    fn check(status: u32) -> io::Result<()> {
        if status == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(status as i32))
        }
    }
    impl Session {
        pub(super) fn block_external_dns(dev: &str) -> io::Result<Self> {
            Self::block_external_port(dev, 53)
        }
        fn block_external_port(dev: &str, port: u16) -> io::Result<Self> {
            let mut name: Vec<_> = dev.encode_utf16().chain([0]).collect();
            let mut luid = NET_LUID_LH::default();
            let mut engine = null_mut();
            let opts = FWPM_SESSION0 {
                flags: FWPM_SESSION_FLAG_DYNAMIC,
                ..Default::default()
            };
            // SAFETY: the interface alias is terminated. All out parameters are
            // live and read only after their respective calls succeed.
            unsafe {
                check(ConvertInterfaceAliasToLuid(name.as_ptr(), &mut luid))?;
                check(FwpmEngineOpen0(
                    null(),
                    RPC_C_AUTHN_WINNT,
                    null(),
                    &opts,
                    &mut engine,
                ))?;
            }
            let session = Self(engine);
            let mut conditions = [FWPM_FILTER_CONDITION0::default(); 2];
            conditions[0].fieldKey = FWPM_CONDITION_IP_REMOTE_PORT;
            conditions[0].matchType = FWP_MATCH_EQUAL;
            conditions[0].conditionValue.r#type = FWP_UINT16;
            conditions[0].conditionValue.Anonymous.uint16 = port;
            conditions[1].fieldKey = FWPM_CONDITION_IP_LOCAL_INTERFACE;
            conditions[1].matchType = FWP_MATCH_NOT_EQUAL;
            conditions[1].conditionValue.r#type = FWP_UINT64;
            // SAFETY: NET_LUID_LH is a union over the initialized 64-bit LUID.
            conditions[1].conditionValue.Anonymous.uint64 = unsafe { &mut luid.Value };
            for layer in [
                FWPM_LAYER_ALE_AUTH_CONNECT_V4,
                FWPM_LAYER_ALE_AUTH_CONNECT_V6,
            ] {
                let mut filter = FWPM_FILTER0 {
                    layerKey: layer,
                    subLayerKey: FWPM_SUBLAYER_UNIVERSAL,
                    numFilterConditions: conditions.len() as u32,
                    filterCondition: conditions.as_mut_ptr(),
                    ..Default::default()
                };
                filter.displayData.name = name.as_mut_ptr();
                filter.action.r#type = FWP_ACTION_BLOCK;
                // SAFETY: WFP copies filter, conditions, name and LUID during this call.
                unsafe {
                    check(FwpmFilterAdd0(session.0, &filter, null_mut(), null_mut()))?;
                }
            }
            Ok(session)
        }
    }
    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: Session uniquely owns the successful open.
            unsafe {
                FwpmEngineClose0(self.0);
            }
        }
    }

    #[test]
    #[ignore = "requires a privileged Windows guest and BIFROST_TEST_TUN"]
    fn filter_expires_with_dynamic_session() {
        use std::net::{TcpListener, TcpStream};
        let tun = std::env::var("BIFROST_TEST_TUN").unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let dst = server.local_addr().unwrap();
        let connect = || TcpStream::connect_timeout(&dst, std::time::Duration::from_secs(2));
        drop(connect().unwrap());
        let session = Session::block_external_port(&tun, dst.port()).unwrap();
        assert_eq!(
            connect().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        drop(session);
        drop(connect().unwrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_family_guard_requires_a_real_interface_and_v6_coverage() {
        let mut a=crate::policy::adapters::compile(&serde_json::json!({"type":"tun","address":"172.20.0.1/30","auto_route":true,"strict_route":true})).unwrap().remove(0);
        assert!(install("", Some(&a)).is_err());
        #[cfg(not(windows))]
        assert!(install("test", Some(&a)).unwrap().is_some());
        a.routes.retain(|n| n.addr().is_ipv4());
        assert!(install("test", Some(&a)).is_err());
        a.strict = false;
        assert!(install("test", Some(&a)).unwrap().is_none());
    }
}
