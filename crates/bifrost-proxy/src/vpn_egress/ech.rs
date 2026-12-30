//! Resolve HTTPS records before installing TUN routes. A missing or rejected
//! ECH configuration must never cause a retry with a cleartext server name.
use hickory_resolver::{
    proto::rr::{rdata::svcb::SvcParamValue, RData, Record, RecordType},
    TokioResolver,
};
use rustls::{client::EchConfig, crypto::aws_lc_rs::hpke, pki_types::EchConfigListBytes};
use std::{io, sync::Arc, time::Duration};

#[derive(Clone, Debug)]
pub struct Config(Arc<Parameters>);
#[derive(Debug)]
struct Parameters {
    mode: EchConfig,
    wire: Box<[u8]>,
}
impl Config {
    pub(crate) fn mode(&self) -> rustls::client::EchMode {
        self.0.mode.clone().into()
    }
    pub(crate) fn wire(&self) -> &[u8] {
        &self.0.wire
    }
    pub fn parse(data: &[u8]) -> io::Result<Self> {
        let mode = EchConfig::new(EchConfigListBytes::from(data), hpke::ALL_SUPPORTED_SUITES)
            .map_err(io::Error::other)?;
        Ok(Self(Arc::new(Parameters {
            mode,
            wire: data.into(),
        })))
    }
}

fn select(records: &[Record]) -> io::Result<Config> {
    records
        .iter()
        .filter_map(|r| {
            let RData::HTTPS(h) = &r.data else {
                return None;
            };
            if h.0.svc_priority == 0 {
                return None;
            }
            h.0.svc_params.iter().find_map(|(_, value)| {
                let SvcParamValue::EchConfigList(data) = value else {
                    return None;
                };
                Config::parse(&data.0).ok().map(|c| (h.0.svc_priority, c))
            })
        })
        .min_by_key(|(priority, _)| *priority)
        .map(|(_, c)| c)
        .ok_or_else(|| io::Error::other("No usable ECH configuration in HTTPS records"))
}
pub async fn discover(name: &str) -> io::Result<Config> {
    let resolver = TokioResolver::builder_tokio()
        .and_then(|b| b.build())
        .map_err(io::Error::other)?;
    let answer = tokio::time::timeout(
        Duration::from_secs(6),
        resolver.lookup(format!("{name}."), RecordType::HTTPS),
    )
    .await?
    .map_err(io::Error::other)?;
    select(answer.answers())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use hickory_resolver::proto::rr::{
        rdata::{
            svcb::{EchConfigList, SvcParamKey},
            HTTPS, SVCB,
        },
        Name,
    };

    #[test]
    fn https_record_priority_and_invalid_lists() {
        let data=STANDARD.decode("AEb+DQBCAAAgACAKBd3IWxN8r8tM7M84drdS0l5+DD2oMWxNFwZzWIGkYAAMAAEAAQABAAIAAQADAAtwdWJsaWMudGVzdAAA").unwrap();
        let record = |priority, wire: Vec<u8>| {
            Record::from_rdata(
                Name::root(),
                60,
                RData::HTTPS(HTTPS(SVCB::new(
                    priority,
                    Name::root(),
                    vec![(
                        SvcParamKey::EchConfigList,
                        SvcParamValue::EchConfigList(EchConfigList(wire)),
                    )],
                ))),
            )
        };
        assert!(select(&[record(0, data.clone()), record(1, vec![0])]).is_err());
        let mut backup = data.clone();
        backup[6] = 1;
        let selected = select(&[record(2, backup), record(1, data.clone())]).unwrap();
        assert_eq!(selected.wire(), data);
    }
}
