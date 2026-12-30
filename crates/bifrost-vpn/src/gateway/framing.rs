use crate::profile;
use serde_json::Value;

pub(super) fn multiplex(g: &Value) -> Option<bool> {
    let Some(m) = g.get("multiplex") else {
        return Some(false);
    };
    if g["type"] != "trojan"
        || !m
            .as_object()?
            .keys()
            .all(|k| matches!(k.as_str(), "enabled" | "protocol" | "padding"))
        || m.get("protocol").is_some_and(|v| v != "h2mux")
        || m.get("padding").is_some_and(|v| v != false)
    {
        return None;
    }
    m.get("enabled").map_or(Some(false), Value::as_bool)
}

pub(super) fn obfs(g: &Value, host: &str, port: u16) -> Option<Option<String>> {
    if g.get("plugin").is_none() && g.get("plugin_opts").is_none() {
        return Some(None);
    }
    if g["type"] != "shadowsocks" || g["plugin"] != "obfs-local" {
        return None;
    }
    let mut authority = None;
    let mut mode = false;
    if let Some(opts) = g.get("plugin_opts") {
        for opt in opts.as_str()?.split(';').filter(|s| !s.is_empty()) {
            match opt.split_once('=')? {
                ("obfs", "http") if !mode => mode = true,
                ("obfs-host", s) if authority.is_none() && profile::valid_host(s) => {
                    authority = Some(s)
                }
                _ => return None,
            }
        }
    }
    let name = authority.unwrap_or(host);
    let mut label = if name.contains(':') {
        format!("[{name}]")
    } else {
        name.into()
    };
    if port != 80 {
        label.push_str(&format!(":{port}"));
    }
    Some(Some(label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn built_in_transports_never_execute_external_options() {
        let base = json!({"type":"shadowsocks","plugin":"obfs-local","plugin_opts":"obfs=http"});
        assert_eq!(obfs(&base, "::1", 443).unwrap().unwrap(), "[::1]:443");
        let mut g = base.clone();
        g["plugin_opts"] = json!("obfs=http;obfs-host=test.example;");
        assert_eq!(obfs(&g, "localhost", 80).unwrap().unwrap(), "test.example");
        for bad in [
            "obfs=tls",
            "obfs=http;obfs=http",
            "obfs-host=a\r\nb",
            "obfs-host=space here",
            "arg",
            "command=x",
            "obfs-host=a;obfs-host=b",
        ] {
            g["plugin_opts"] = json!(bad);
            assert!(obfs(&g, "localhost", 80).is_none())
        }
        g["plugin"] = json!("/bin/external");
        assert!(obfs(&g, "localhost", 80).is_none());
        let mut m = json!({"type":"trojan","multiplex":{"enabled":true,"protocol":"h2mux","padding":false}});
        assert_eq!(multiplex(&m), Some(true));
        for bad in [
            json!({"protocol":"yamux"}),
            json!({"padding":true}),
            json!({"max_connections":1}),
            json!({"enabled":1}),
        ] {
            m["multiplex"] = bad;
            assert!(multiplex(&m).is_none())
        }
        m["type"] = json!("tuic");
        m["multiplex"] = json!({"enabled":true});
        assert!(multiplex(&m).is_none())
    }
}
