use super::*;
use bifrost_vpn_control::tuning::{apply_quic_update, TuningUpdateError};

pub(crate) async fn handle(req: Request<Incoming>, state: SharedAdminState) -> Response<BoxBody> {
    let Some(cm) = &state.config_manager else {
        return error_response(StatusCode::CONFLICT, "Missing configuration manager");
    };
    match *req.method() {
        Method::GET => json_response(&cm.vpn_quic().await),
        Method::PUT => match Limited::new(req.into_body(), 4096).collect().await {
            Ok(body) => match apply_quic_update(cm, &body.to_bytes()).await {
                Ok(next) => {
                    state.quic_metrics.bump_config_version();
                    json_response(&next)
                }
                Err(TuningUpdateError::BadRequest(msg)) => {
                    error_response(StatusCode::BAD_REQUEST, &msg)
                }
                Err(TuningUpdateError::Conflict(msg)) => error_response(StatusCode::CONFLICT, &msg),
                Err(TuningUpdateError::Internal(msg)) => {
                    error_response(StatusCode::INTERNAL_SERVER_ERROR, &msg)
                }
            },
            Err(_) => error_response(StatusCode::BAD_REQUEST, "Invalid QUIC update"),
        },
        _ => method_not_allowed(),
    }
}
