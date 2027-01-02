use super::*;
use bifrost_vpn_control::tuning::{apply_tunnel_update, TuningUpdateError};

pub(crate) async fn handle(req: Request<Incoming>, state: SharedAdminState) -> Response<BoxBody> {
    let Some(cm) = &state.config_manager else {
        return error_response(StatusCode::CONFLICT, "Missing configuration manager");
    };
    match *req.method() {
        Method::GET => json_response(&cm.vpn_tunnel().await),
        Method::PUT => match Limited::new(req.into_body(), 4096).collect().await {
            Ok(body) => match apply_tunnel_update(cm, &body.to_bytes()).await {
                Ok(tuning) => json_response(&tuning),
                Err(TuningUpdateError::BadRequest(msg)) => {
                    error_response(StatusCode::BAD_REQUEST, &msg)
                }
                Err(TuningUpdateError::Conflict(msg)) => error_response(StatusCode::CONFLICT, &msg),
                Err(TuningUpdateError::Internal(msg)) => {
                    error_response(StatusCode::INTERNAL_SERVER_ERROR, &msg)
                }
            },
            Err(_) => error_response(StatusCode::BAD_REQUEST, "Invalid tunnel update"),
        },
        _ => method_not_allowed(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn tunnel_handler_returns_conflict_without_config_manager() {
        let state = Arc::new(crate::state::AdminState::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let io = hyper_util::rt::TokioIo::new(stream);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    io,
                    hyper::service::service_fn(move |req| {
                        let st = Arc::clone(&state);
                        async move { Ok::<_, std::convert::Infallible>(handle(req, st).await) }
                    }),
                )
                .await;
        });
        let resp = tokio::task::spawn_blocking(move || {
            bifrost_core::direct_ureq_agent()
                .get(&format!("http://{addr}/_bifrost/api/config/vpn/tunnel"))
                .call()
        })
        .await
        .unwrap();
        assert!(matches!(
            resp,
            Err(bifrost_core::admin_http::Error::Status(409, _))
        ));
        drop(resp);
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("tunnel test connection should close")
            .expect("tunnel test server");
    }
}
