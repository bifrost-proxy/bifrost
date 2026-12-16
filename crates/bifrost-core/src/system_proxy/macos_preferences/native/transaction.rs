//! Mutation surface: only HTTP(S) flag/host/port and ExceptionsList. The
//! current raw dictionary is copied under the same lock as the batch CAS.
use super::*;
use crate::system_proxy::macos_owned::{
    batch::{Batch, Outcome as BatchOutcome, Patch, Transaction},
    inventory::Selection,
    Service,
};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    // Only the address is used; CoreFoundation owns this opaque constant.
    static kCFTypeArrayCallBacks: u8;
    fn CFArrayCreate(a: Ref, values: *const Ref, count: isize, callbacks: Ref) -> Ref;
}

fn number(values: Ref, key: &str, number: i64) -> Result<()> {
    let key = string(key)?;
    // SAFETY: the native signed integer is copied before returning. The
    // mutable CF dictionary retains key and number beyond the call.
    unsafe {
        let value = Owned::new(
            CFNumberCreate(ptr::null(), SINT64, (&number as *const i64).cast()),
            "create proxy number",
        )?;
        CFDictionarySetValue(values, key.0, value.0);
    }
    Ok(())
}

fn set_protocol(values: Ref, prefix: &str, before: &Protocol, after: &Protocol) -> Result<()> {
    // Do not normalize unrelated keys (even missing vs explicit 0).
    if before.enabled != after.enabled {
        number(values, &format!("{prefix}Enable"), i64::from(after.enabled))?;
    }
    if before.host != after.host {
        let key = string(&format!("{prefix}Proxy"))?;
        // SAFETY: values is a mutable copy. The dictionary retains strings.
        unsafe {
            if after.host.is_empty() {
                CFDictionaryRemoveValue(values, key.0);
            } else {
                let host = string(&after.host)?;
                CFDictionarySetValue(values, key.0, host.0);
            }
        }
    }
    if before.port != after.port {
        let key = format!("{prefix}Port");
        if after.port == 0 {
            let key = string(&key)?;
            // SAFETY: live key and mutable copy.
            unsafe { CFDictionaryRemoveValue(values, key.0) };
        } else {
            number(values, &key, i64::from(after.port))?;
        }
    }
    Ok(())
}

fn set_bypass(values: Ref, list: &[String]) -> Result<()> {
    let key = string("ExceptionsList")?;
    if list.is_empty() {
        // SAFETY: live key and mutable copy.
        unsafe { CFDictionaryRemoveValue(values, key.0) };
        return Ok(());
    }
    let strings = list
        .iter()
        .map(|entry| string(entry))
        .collect::<Result<Vec<_>>>()?;
    let refs: Vec<Ref> = strings.iter().map(|item| item.0).collect();
    // SAFETY: all strings remain live for the copying call. Standard CF
    // callbacks retain elements, and the dictionary retains the copied array.
    unsafe {
        let array = Owned::new(
            CFArrayCreate(
                ptr::null(),
                refs.as_ptr(),
                refs.len() as isize,
                (&raw const kCFTypeArrayCallBacks).cast(),
            ),
            "create proxy exceptions",
        )?;
        CFDictionarySetValue(values, key.0, array.0);
    }
    Ok(())
}

struct ListedSession<'a> {
    session: &'a mut Session,
    scope: Selection,
}

impl Session {
    pub(in crate::system_proxy::macos_preferences) fn execute_listed(
        &mut self,
        batch: &Batch,
        listed: Vec<Service>,
    ) -> BatchOutcome {
        batch.execute(&mut ListedSession {
            session: self,
            scope: Selection::Listed(listed),
        })
    }
}

impl Transaction for ListedSession<'_> {
    fn lock(&mut self) -> Result<()> {
        Preferences::lock(self.session)
    }
    fn unlock(&mut self) -> Result<()> {
        Preferences::unlock(self.session)
    }
    fn check_deadline(&self) -> Result<()> {
        self.session.check_deadline()
    }
    fn commit(&mut self) -> Result<()> {
        Preferences::commit(self.session)
    }
    fn apply(&mut self) -> Result<()> {
        Preferences::apply(self.session)
    }
    fn synchronize(&mut self) {
        Preferences::synchronize(self.session)
    }

    fn inventory(&mut self) -> Result<crate::system_proxy::macos_owned::Inventory> {
        self.scope.finish(self.session.inventory(&self.scope)?)
    }

    fn stage(&mut self, patch: &Patch) -> Result<()> {
        self.check_deadline()?;
        let root_key = string("NetworkServices")?;
        let path = string(&format!("/NetworkServices/{}/Proxies", patch.id))?;
        // SAFETY: validate each raw ancestor, rejecting __LINK__. Copy before
        // staging; no borrowed GetValue references survive a preference edit.
        let values = unsafe {
            let root = plain_dictionary(SCPreferencesGetValue(
                self.session.preferences.0,
                root_key.0,
            ))?;
            let service = plain_dictionary(get(root, &patch.id)?)?;
            let raw = plain_dictionary(get(service, "Proxies")?)?;
            Owned::new(
                CFDictionaryCreateMutableCopy(ptr::null(), 0, raw),
                "copy proxy dictionary",
            )?
        };
        set_protocol(values.0, "HTTP", &patch.expected.http, &patch.desired.http)?;
        set_protocol(
            values.0,
            "HTTPS",
            &patch.expected.https,
            &patch.desired.https,
        )?;
        if patch.expected.bypass != patch.desired.bypass {
            set_bypass(values.0, &patch.desired.bypass)?;
        }
        // SAFETY: preferences is still locked and path/values are owned.
        checked(
            unsafe { SCPreferencesPathSetValue(self.session.preferences.0, path.0, values.0) },
            "stage proxy settings",
        )
    }
}
