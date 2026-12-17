//! Public SystemConfiguration service APIs provide identity, enabled state and
//! the current location. Also inspect the raw property-list path: a normalized
//! protocol configuration must not hide links or credential metadata.
use super::*;
use crate::system_proxy::macos_owned::{
    inventory::{Observation, Selection, Settings},
    Inventory,
};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFArrayGetTypeID() -> usize;
    fn CFDictionaryGetCount(dictionary: Ref) -> isize;
    fn CFDictionaryGetKeysAndValues(dictionary: Ref, keys: *mut Ref, values: *mut Ref);
    fn CFEqual(a: Ref, b: Ref) -> Boolean;
}

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCNetworkServiceGetEnabled(service: Ref) -> Boolean;
    fn SCNetworkProtocolGetConfiguration(protocol: Ref) -> Ref;
    fn SCNetworkProtocolGetEnabled(protocol: Ref) -> Boolean;
}

fn exceptions(values: Ref) -> Result<Vec<String>> {
    let array = get(values, "ExceptionsList")?;
    if array.is_null() {
        return Ok(vec![]);
    }
    // SAFETY: verify the type before using array accessors. The session owns
    // all borrowed values until its next edit/synchronize.
    unsafe {
        if CFGetTypeID(array) != CFArrayGetTypeID() {
            return Err(invalid("proxy bypass array"));
        }
        (0..CFArrayGetCount(array))
            .map(|index| read_string(CFArrayGetValueAtIndex(array, index)))
            .collect()
    }
}

pub(super) fn proxy_property(values: Ref, key: &str) -> Result<Property> {
    // Do not even decode a username or password. Only key presence matters.
    if !["HTTP", "HTTPS"].iter().any(|prefix| {
        key.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(suffix, "Enable" | "Port" | "Proxy" | "ProxyAuthenticated")
        })
    }) {
        return Ok(if get(values, key)?.is_null() {
            Property::Missing
        } else {
            Property::Other
        });
    }
    property(values, key)
}

fn external_proxy(values: Ref) -> Result<bool> {
    for key in [
        "SOCKSEnable",
        "ProxyAutoConfigEnable",
        "ProxyAutoDiscoveryEnable",
    ] {
        if !matches!(
            property(values, key)?,
            Property::Missing | Property::Number(0)
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn all_service_ids(root: Ref) -> Result<Vec<String>> {
    // SAFETY: plain_dictionary checked root; the array has room for every
    // key in this immutable dictionary and keys are decoded before return.
    unsafe {
        let count = CFDictionaryGetCount(root);
        if !(0..=16384).contains(&count) {
            return Err(invalid("service count"));
        }
        let mut keys = vec![ptr::null(); count as usize];
        CFDictionaryGetKeysAndValues(root, keys.as_mut_ptr(), ptr::null_mut());
        keys.into_iter().map(read_string).collect()
    }
}

impl Session {
    pub(in crate::system_proxy::macos_preferences) fn inventory(
        &mut self,
        selection: &Selection,
    ) -> Result<Inventory> {
        self.check_deadline()?;
        let mut result = Inventory {
            services: vec![],
            all_ids: vec![],
        };
        // SAFETY: every Copy result is retained for its borrowed members'
        // entire lifetime. No mutation, synchronize or unlock inside this loop.
        unsafe {
            let set = SCNetworkSetCopyCurrent(self.preferences.0);
            if set.is_null() && SCError() == 1004 {
                // kSCStatusNoKey during boot
                return Ok(result);
            }
            let set = Owned::new(set, "current set")?;
            let services = Owned::new(SCNetworkSetCopyServices(set.0), "current services")?;
            if CFArrayGetCount(services.0) == 0 {
                return Ok(result);
            }
            let root_key = string("NetworkServices")?;
            let root = plain_dictionary(SCPreferencesGetValue(self.preferences.0, root_key.0))?;
            result.all_ids = all_service_ids(root)?;
            let kind = string("Proxies")?;
            for index in 0..CFArrayGetCount(services.0) {
                self.check_deadline()?;
                let service = CFArrayGetValueAtIndex(services.0, index);
                let id = read_string(SCNetworkServiceGetServiceID(service))?;
                let raw_name = SCNetworkServiceGetName(service);
                if raw_name.is_null() {
                    // finish() still requires every selected name/ID to match.
                    continue;
                }
                let name = read_string(raw_name)?;
                if !selection.includes(&id, &name) {
                    continue;
                }
                let raw = plain_dictionary(get(root, &id)?)?;
                let values = get(raw, "Proxies")?;
                let mut entry = Observation {
                    id: Some(id),
                    name,
                    enabled: SCNetworkServiceGetEnabled(service) != 0,
                    protected: true,
                    competing: false,
                    settings: None,
                };
                if !values.is_null() {
                    let values = plain_dictionary(values)?;
                    let protocol = Owned::new(
                        SCNetworkServiceCopyProtocol(service, kind.0),
                        "proxy protocol",
                    )?;
                    let configuration = SCNetworkProtocolGetConfiguration(protocol.0);
                    let active = SCNetworkProtocolGetEnabled(protocol.0) != 0;
                    let inactive = !get(values, "__INACTIVE__")?.is_null();
                    if active
                        && !inactive
                        && (configuration.is_null() && CFDictionaryGetCount(values) != 0
                            || !configuration.is_null() && CFEqual(configuration, values) == 0)
                    {
                        return Err(invalid("inconsistent proxy configuration"));
                    }
                    let settings = Settings {
                        http: inspect_protocol(Field::Http, |key| proxy_property(values, key))?,
                        https: inspect_protocol(Field::Https, |key| proxy_property(values, key))?,
                        bypass: exceptions(values)?,
                    };
                    entry.protected = !active || inactive;
                    entry.competing = external_proxy(values)?;
                    entry.settings = Some(settings);
                }
                result.services.push(entry);
            }
            // The caller resolves public eligibility and service ordering
            // separately. The raw SC order is not stable and not authoritative.
        }
        Ok(result)
    }
}
