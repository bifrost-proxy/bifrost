use super::ResolvedRules;

#[derive(Default, Debug, Clone, Copy)]
pub struct NetworkFeatures {
    pub process_info: Option<bool>,
    pub sniff: Option<bool>,
}

impl NetworkFeatures {
    pub(crate) fn policy_only(self) -> bool {
        self.process_info.map_or_else(
            crate::utils::process_info::policy_only_attribution,
            |enabled| !enabled,
        )
    }
}

pub trait RulesResolver: Send + Sync {
    /// Authenticated ingress must not dial the private overlay via ordinary
    /// sockets. Scoped resolvers opt in where a private network is active.
    fn private_network_reserved(&self) -> bool {
        false
    }

    fn network_features(&self) -> NetworkFeatures {
        NetworkFeatures::default()
    }

    fn values(&self) -> std::collections::HashMap<String, String> {
        std::collections::HashMap::new()
    }

    fn resolve(&self, url: &str, method: &str) -> ResolvedRules {
        self.resolve_with_context(
            url,
            method,
            &std::collections::HashMap::new(),
            &std::collections::HashMap::new(),
        )
    }

    fn resolve_with_context(
        &self,
        url: &str,
        method: &str,
        req_headers: &std::collections::HashMap<String, String>,
        req_cookies: &std::collections::HashMap<String, String>,
    ) -> ResolvedRules;

    /// Re-resolve once the upstream response is available, so response-dependent
    /// filters (`includeFilter://s:NNN`, `includeFilter://resH:...`) can be evaluated
    /// against the real response. The default implementation ignores the response data
    /// and falls back to request-phase resolution.
    fn resolve_with_response_context(
        &self,
        url: &str,
        method: &str,
        req_headers: &std::collections::HashMap<String, String>,
        req_cookies: &std::collections::HashMap<String, String>,
        _res_status: u16,
        _res_headers: &std::collections::HashMap<String, String>,
    ) -> ResolvedRules {
        self.resolve_with_context(url, method, req_headers, req_cookies)
    }

    fn has_response_rules_for_host(&self, _host: &str) -> bool {
        false
    }

    fn has_breakpoint_rules_for_host(&self, _host: &str) -> bool {
        false
    }

    fn has_tls_auto_intercept_route_rules_for_host(&self, _host: &str) -> bool {
        false
    }
}

#[derive(Default)]
pub struct NoOpRulesResolver;

impl RulesResolver for NoOpRulesResolver {
    fn resolve_with_context(
        &self,
        _url: &str,
        _method: &str,
        _req_headers: &std::collections::HashMap<String, String>,
        _req_cookies: &std::collections::HashMap<String, String>,
    ) -> ResolvedRules {
        ResolvedRules {
            name_independent_route: true,
            ..Default::default()
        }
    }
}
