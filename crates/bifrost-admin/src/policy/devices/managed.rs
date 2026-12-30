//! A device owns both credentials. This is separate from a proxy-only binding,
//! which explicitly authorizes the proxy credential to act as a private peer.
use super::*;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Network {
    pub ip: Option<IpAddr>,
    #[serde(default)]
    pub via_proxy: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub system_interface: bool,
    #[serde(default)]
    pub tcp: Vec<u16>,
    #[serde(default)]
    pub udp: Vec<u16>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Pair {
    pub id: String,
    pub network: Network,
}

impl Store {
    pub(super) fn owner(&self, id: &str) -> Option<&String> {
        self.pairs
            .iter()
            .find(|(_, pair)| pair.id == id)
            .map(|(owner, _)| owner)
    }

    pub(super) fn is_paired_peer(&self, id: &str) -> bool {
        self.owner(id).is_some()
    }

    pub(super) fn valid_pairs(&self) -> bool {
        let mut ids = std::collections::HashSet::new();
        self.pairs.iter().all(|(id, pair)| {
            let (Some(proxy), Some(peer)) = (self.rows.get(id), self.rows.get(&pair.id)) else {
                return false;
            };
            let Some(IpAddr::V4(ip)) = peer.address else {
                return false;
            };
            ids.insert(&pair.id)
                && proxy.protocol != "wireguard"
                && !proxy.private_only
                && peer.protocol == "wireguard"
                && !peer.private_only
                && proxy.enabled == peer.enabled
                && ip.octets()[..3] == [10, 77, 0]
                && (2..=254).contains(&ip.octets()[3])
                && peer.address == pair.network.ip
                && self
                    .rows
                    .values()
                    .filter(|r| r.address == peer.address)
                    .count()
                    == 1
                && pair.network.valid()
                && !self.private_bindings.contains_key(id)
                && !self.private_bindings.values().any(|v| v == &pair.id)
        })
    }

    pub(super) fn present(&self, rows: &mut [Value], accounts: &BTreeMap<String, Account>) {
        if self.pairs.is_empty() {
            return;
        }
        let owners: BTreeMap<_, _> = self
            .pairs
            .iter()
            .map(|(owner, pair)| (pair.id.as_str(), owner))
            .collect();
        for row in rows.iter_mut().filter(|r| r["managed"] == true) {
            let id = row["id"].as_str().unwrap();
            if let Some(pair) = self.pairs.get(id) {
                row["pair"] = json!(pair);
                row["private_ip"] = json!(pair.network.ip);
                if let Some(account) = accounts.get(&pair.id) {
                    row["wireguard_status"] = json!(account.wireguard_status());
                }
            } else if let Some(owner) = owners.get(id) {
                row["owner_id"] = json!(owner);
            }
        }
    }

    pub(super) fn check_action(&self, command: &Command) -> Result<(), String> {
        match command {
            Command::Edit { id, .. }
            | Command::Enable { id, .. }
            | Command::Rotate { id }
            | Command::Delete { id }
            | Command::Export { id, .. }
                if self.owner(id).is_some() =>
            {
                Err("Manage both credentials through the parent device".into())
            }
            Command::BindPrivate { id, private_id }
            | Command::ExportMixed { id, private_id, .. }
                if self.pairs.contains_key(id) || self.owner(private_id).is_some() =>
            {
                Err("Paired credentials cannot be reassigned".into())
            }
            _ => Ok(()),
        }
    }

    pub(super) fn configure(
        &mut self,
        state: &State,
        id: &str,
        mut network: Network,
    ) -> Result<(), String> {
        let proxy = &self.rows[id];
        if proxy.protocol == "wireguard" || self.private_bindings.contains_key(id) {
            return Err("Choose an unbound proxy device".into());
        }
        if network.system_interface && (!network.tcp.is_empty() || !network.udp.is_empty()) {
            return Err("System interfaces require host firewall rules, not loopback ports".into());
        }
        if !network.valid() {
            return Err("Use up to 128 unique, non-zero local ports".into());
        }
        let listener = state.account_listener("wireguard")?;
        let Endpoint::Wireguard {
            private_network: true,
            reserved,
            ..
        } = &listener.endpoint
        else {
            return Err("Private WireGuard listener required".into());
        };
        if let Some(pair) = self.pairs.get_mut(id) {
            if network.ip.is_some() && network.ip != pair.network.ip {
                return Err("A device's assigned IP is immutable".into());
            }
            network.ip = pair.network.ip;
            pair.network = network;
            return Ok(());
        }
        let address = (2..=254)
            .map(|i| IpAddr::from([10, 77, 0, i]))
            .find(|ip| {
                network.ip.is_none_or(|requested| requested == *ip)
                    && !reserved.contains(ip)
                    && !self.rows.values().any(|r| r.address == Some(*ip))
            })
            .ok_or("No available private IP in 10.77.0.2–254 for this request")?;
        network.ip = Some(address);
        let peer = uuid::Uuid::new_v4().to_string();
        self.rows.insert(
            peer.clone(),
            Record {
                protocol: "wireguard".into(),
                name: proxy.name.clone(),
                target: "auto".into(),
                enabled: proxy.enabled,
                secret: listener.generate(),
                feed_secret: None,
                address: network.ip,
                private_only: false,
            },
        );
        self.pairs.insert(id.into(), Pair { id: peer, network });
        Ok(())
    }

    pub(super) fn remove_pair(&mut self, id: &str, ha: bool) -> Result<(), String> {
        let Some(pair) = self.pairs.remove(id) else {
            return Ok(());
        };
        self.rows.remove(&pair.id);
        if let Some(policy) = &mut self.private_network_policy {
            let original = policy.clone();
            policy
                .rules
                .retain(|r| r.from != pair.id && r.to != pair.id);
            for group in &mut policy.groups {
                group.members.retain(|m| m != &pair.id);
                if group.members.len() < 2 {
                    group.mutual = false;
                    group.full = false;
                }
            }
            if *policy != original {
                if ha {
                    return Err("HA requires coordinated ACL removal".into());
                }
                policy.revision = policy
                    .revision
                    .checked_add(1)
                    .ok_or("Private policy revision overflow")?;
            }
        }
        Ok(())
    }
}

impl Network {
    fn valid(&self) -> bool {
        (!self.system_interface || (self.tcp.is_empty() && self.udp.is_empty()))
            && private_policy::valid_ports(&self.tcp, &self.udp, false)
    }

    pub(super) fn routes(&self, config: &mut Value) {
        if self.via_proxy {
            let endpoint = &mut config["endpoints"][0];
            endpoint["detour"] = json!("gateway");
            // Keep nested WireGuard packets below the outer QUIC/Hysteria 2
            // unfragmented datagram ceiling (~1305 B) to avoid 2-for-1 fragmentation.
            endpoint["mtu"] = json!(1200);
            endpoint["peers"][0]["address"] = json!("127.0.0.1");
        }
        if self.system_interface {
            config["endpoints"][0]["system"] = json!(true);
            return;
        }
        // sing-box maps traffic to the endpoint's own address to loopback.
        // Fence other inbound traffic before DNS and private-LAN shortcuts.
        let rules = config["route"]["rules"].as_array_mut().unwrap();
        rules.insert(0, json!({"inbound":["private-network"],"action":"reject"}));
        for (protocol, ports) in [("udp", &self.udp), ("tcp", &self.tcp)] {
            if !ports.is_empty() {
                rules.insert(0,json!({"inbound":["private-network"],"source_ip_cidr":["10.77.0.0/24"],
                    "ip_cidr":["127.0.0.1/32"],"network":protocol,"port":ports,"action":"route","outbound":"DIRECT"}));
            }
        }
    }
}
