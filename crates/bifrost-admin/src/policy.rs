//! HTTP adapter for the policy center (domain implementation lives in `bifrost-policy`).
use crate::handlers::{error_response, json_response, BoxBody as AdminBoxBody};
use http_body_util::{BodyExt, Limited};
use hyper::{body::Incoming, Method, Request, Response, StatusCode};

pub use bifrost_policy::policy::*;

pub(crate) async fn handle(
    req: Request<Incoming>,
    state: crate::state::SharedAdminState,
    path: &str,
) -> Response<AdminBoxBody> {
    if path == "/api/policy/stats" && req.method() == Method::GET {
        return json_response(&state.policies.stats());
    }
    if path != "/api/policy" {
        return error_response(StatusCode::NOT_FOUND, "Unknown policy endpoint");
    }
    if req.method() == Method::GET {
        let v = state.policies.view();
        if v.broken {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "Invalid policy storage");
        }
        return json_response(&*v);
    }
    if req.method() != Method::POST {
        return error_response(StatusCode::METHOD_NOT_ALLOWED, "Expected POST");
    }
    let Ok(body) = Limited::new(req.into_body(), 512 * 1024).collect().await else {
        return error_response(StatusCode::PAYLOAD_TOO_LARGE, "Policy exceeds 512 KiB");
    };
    let Ok(action) = serde_json::from_slice::<Action>(&body.to_bytes()) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid policy request");
    };
    match tokio::task::spawn_blocking(move || state.policies.execute(action)).await {
        Ok(Ok(v)) => json_response(&v),
        Ok(Err(e)) => error_response(
            if e.starts_with("Revision conflict") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            },
            &e,
        ),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "Policy task failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn fixture() -> Document {
        serde_json::from_value(json!({
 "nodes":[{"id":"sg","endpoint":"trojan://sg.test:8443","credential":"SG"}],
 "sets":[{"id":"media","entries":["example.org","192.0.2.0/24"]}],
 "groups":[{"id":"video","options":["sg","direct"],"default":"sg","mode":"select"}],
 "routes":[{"set":"media","group":"video"}],
 "bindings":[{"protocol":"trojan","user":"phone","target":"auto"},{"protocol":"ss","user":"phone","target":"direct"}]
 })).unwrap()
    }

    #[tokio::test]
    async fn admin_api_lifecycle() {
        use crate::test_support::TestAdminState;
        use hyper::service::service_fn;
        use hyper_util::rt::TokioIo;
        let harness = TestAdminState::builder().build();
        let state = harness.state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/_bifrost/api/policy",
            listener.local_addr().unwrap()
        );
        let task = tokio::spawn(async move {
            while let Ok((socket, addr)) = listener.accept().await {
                let state = state.clone();
                tokio::spawn(async move {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(socket),
                            service_fn(move |req| {
                                let state = state.clone();
                                async move {
                                    Ok::<_, std::convert::Infallible>(
                                        crate::router::AdminRouter::handle(
                                            req,
                                            state,
                                            None,
                                            Some(addr),
                                        )
                                        .await,
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let send = |v: Value| client.post(&url).json(&v).send();
        let publish = json!({"action":"publish","revision":0,"document":fixture()});
        assert_eq!(client.get(&url).send().await.unwrap().status(), 200);
        assert_eq!(
            client
                .get(format!("{url}/stats"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            send(json!({"action":"validate","document":fixture()}))
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(send(publish.clone()).await.unwrap().status(), 200);
        assert_eq!(send(publish).await.unwrap().status(), 409);
        let v: Value = send(
            json!({"action":"explain","protocol":"trojan","user":"phone","host":"example.org"}),
        )
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(v["target"], "sg");
        assert_eq!(
            send(json!({"action":"rollback","revision":1,"to":0}))
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            send(json!({"action":"rollback","revision":2,"to":500}))
                .await
                .unwrap()
                .status(),
            400
        );
        assert_eq!(send(json!({"action":"other"})).await.unwrap().status(), 400);
        assert_eq!(
            client
                .post(&url)
                .body("x".repeat(530000))
                .send()
                .await
                .unwrap()
                .status(),
            413
        );
        assert_eq!(
            client
                .get(format!("{url}/bad"))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        assert_eq!(client.delete(&url).send().await.unwrap().status(), 405);
        task.abort();
    }
}
