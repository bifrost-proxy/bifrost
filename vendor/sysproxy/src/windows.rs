use crate::{Error, Result, Sysproxy};
use std::ptr::null;
use std::{net::SocketAddr, str::FromStr};
use windows_sys::Win32::Networking::WinInet::{
    InternetSetOptionA, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED,
};
use winreg::{enums, RegKey};

const SUB_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";

impl Sysproxy {
    pub fn get_system_proxy() -> Result<Sysproxy> {
        let hkcu = RegKey::predef(enums::HKEY_CURRENT_USER);
        let cur_var = hkcu.open_subkey_with_flags(SUB_KEY, enums::KEY_READ)?;

        Self::read_proxy(&cur_var)
    }

    fn read_proxy(cur_var: &RegKey) -> Result<Sysproxy> {
        let enable = cur_var.get_value::<u32, _>("ProxyEnable")? == 1u32;
        let server = cur_var.get_value::<String, _>("ProxyServer")?;
        let server = server.as_str();

        let socket = SocketAddr::from_str(server).or(Err(Error::ParseStr))?;
        let host = socket.ip().to_string();
        let port = socket.port();

        let bypass = cur_var.get_value("ProxyOverride").unwrap_or("".into());

        Ok(Sysproxy {
            enable,
            host,
            port,
            bypass,
        })
    }

    pub fn set_system_proxy(&self) -> Result<()> {
        let hkcu = RegKey::predef(enums::HKEY_CURRENT_USER);
        let cur_var = hkcu.open_subkey_with_flags(SUB_KEY, enums::KEY_SET_VALUE)?;

        self.write_proxy(&cur_var)?;

        // flush settings
        unsafe {
            InternetSetOptionA(null(), INTERNET_OPTION_SETTINGS_CHANGED, null(), 0);
            InternetSetOptionA(null(), INTERNET_OPTION_REFRESH, null(), 0);
        }

        Ok(())
    }

    fn write_proxy(&self, cur_var: &RegKey) -> Result<()> {
        let enable = if self.enable { 1u32 } else { 0u32 };
        let server = format!("{}:{}", self.host, self.port);
        let bypass = self.bypass.as_str();

        cur_var.set_value("ProxyEnable", &enable)?;
        cur_var.set_value("ProxyServer", &server)?;
        cur_var.set_value("ProxyOverride", &bypass)?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_round_trip_uses_isolated_key() {
        // Never change Internet Settings or broadcast a refresh from this test.
        let hkcu = RegKey::predef(enums::HKEY_CURRENT_USER);
        let path = format!(
            r"Software\BifrostSysproxyTest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let (key, _) = hkcu.create_subkey(&path).unwrap();
        let check = std::panic::catch_unwind(|| {
            let mut proxy = Sysproxy {
                enable: true,
                host: "127.0.0.1".into(),
                port: 9900,
                bypass: "localhost;*.测试".into(),
            };
            proxy.write_proxy(&key).unwrap();
            assert_eq!(key.get_value::<u32, _>("ProxyEnable").unwrap(), 1);
            assert_eq!(
                key.get_value::<String, _>("ProxyServer").unwrap(),
                "127.0.0.1:9900"
            );
            assert_eq!(Sysproxy::read_proxy(&key).unwrap(), proxy);
            proxy.enable = false;
            proxy.write_proxy(&key).unwrap();
            assert_eq!(Sysproxy::read_proxy(&key).unwrap(), proxy);
            key.delete_value("ProxyOverride").unwrap();
            assert!(Sysproxy::read_proxy(&key).unwrap().bypass.is_empty());
            key.set_value("ProxyServer", &"invalid").unwrap();
            assert!(matches!(Sysproxy::read_proxy(&key), Err(Error::ParseStr)));
        });
        drop(key);
        hkcu.delete_subkey(&path).unwrap();
        if let Err(err) = check {
            std::panic::resume_unwind(err);
        }
    }
}
