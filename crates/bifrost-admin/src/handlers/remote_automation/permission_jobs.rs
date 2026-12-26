//! A browser can disconnect or retry while the user is in a system dialog.
//! Keep the work independent of the HTTP connection and never queue resets.
use super::*;
use crate::handlers::json_response_with_status;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
pub(super) struct OpenPermission {
    permission_id: String,
    target: Option<String>,
    #[serde(default)]
    background: bool,
    #[serde(default)]
    settings_only: bool,
}

struct Job {
    dir: PathBuf,
    key: (String, bool),
    id: String,
    result: Mutex<Option<(Instant, Value)>>,
}

static JOBS: Mutex<Vec<Arc<Job>>> = Mutex::new(Vec::new());

impl Job {
    fn expired(&self) -> bool {
        self.result
            .lock()
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() >= Duration::from_secs(120))
    }

    fn response(&self) -> Response<BoxBody> {
        if let Some((_, result)) = self.result.lock().as_ref() {
            return json_response(result);
        }
        json_response_with_status(
            StatusCode::ACCEPTED,
            &json!({"request_id":self.id,"pending":true}),
        )
    }
}

pub(super) fn result(dir: &std::path::Path, query: &str) -> Response<BoxBody> {
    let id = url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "request_id")
        .map(|(_, v)| v);
    let job = JOBS
        .lock()
        .iter()
        .find(|j| j.dir == dir && Some(j.id.as_str()) == id.as_deref() && !j.expired())
        .cloned();
    match job {
        Some(j) => j.response(),
        None => error_response(
            StatusCode::NOT_FOUND,
            "Permission request expired. Refresh permissions.",
        ),
    }
}

// Legacy requests must also participate in exclusion. A stale browser tab
// must not replace the helper while a new tab is waiting for consent.
fn reserve(
    jobs: &mut Vec<Arc<Job>>,
    dir: &std::path::Path,
    body: &OpenPermission,
) -> Result<Arc<Job>, Box<Response<BoxBody>>> {
    jobs.retain(|j| !j.expired());
    let key = (body.permission_id.clone(), body.settings_only);
    if let Some(active) = jobs
        .iter()
        .find(|job| job.dir == dir && job.result.lock().is_none())
    {
        return Err(Box::new(if body.background && active.key == key {
            active.response()
        } else {
            error_response(
                StatusCode::CONFLICT,
                "Another permission request is in progress.",
            )
        }));
    }
    if jobs.len() >= 64 {
        let Some(index) = jobs.iter().position(|job| job.result.lock().is_some()) else {
            return Err(Box::new(error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "Permission requests are busy.",
            )));
        };
        jobs.remove(index);
    }
    let job = Arc::new(Job {
        dir: dir.to_owned(),
        id: uuid::Uuid::new_v4().to_string(),
        key,
        result: Mutex::new(None),
    });
    jobs.push(job.clone());
    Ok(job)
}

pub(super) async fn open(
    manager: SharedAutomationManager,
    body: OpenPermission,
) -> Response<BoxBody> {
    if body.background
        && (!matches!(
            body.permission_id.as_str(),
            "accessibility" | "screen_recording" | "automation"
        ) || !matches!(
            body.target.as_deref(),
            None | Some("local" | "carrier" | "helper")
        ))
    {
        return error_response(StatusCode::BAD_REQUEST, "Invalid permission request");
    }
    let job = match reserve(&mut JOBS.lock(), manager.data_dir(), &body) {
        Ok(job) => job,
        Err(response) => return *response,
    };
    let id = body.permission_id;
    let target = body.target;
    let settings_only = body.settings_only;
    let execute = async move {
        let effective = if cfg!(target_os = "macos") {
            "helper"
        } else {
            target.as_deref().unwrap_or("local")
        }
        .to_string();
        let permission = id.clone();
        blocking(move || {
            if settings_only {
                manager.open_permission_pane(&permission)
            } else {
                manager.open_permission_settings_for_target(&permission, target.as_deref())
            }
        })
        .await
        .map(|url| json!({"success":true,"permission_id":id,"target":effective,"opened_url":url}))
    };
    let accepted = job.response();
    let task = tokio::spawn(async move {
        let result = execute.await;
        let snapshot = match &result {
            Ok(v) => v.clone(),
            Err(e) => json!({"success":false,"error":e.to_string()}),
        };
        *job.result.lock() = Some((Instant::now(), snapshot));
        result
    });
    if body.background {
        return accepted;
    }
    match task.await {
        Ok(Ok(v)) => json_response(&v),
        Ok(Err(e)) => automation_error_response(&e),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "Permission task failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    #[test]
    fn active_requests_are_never_evicted_or_replayed_by_legacy_clients() {
        let mut jobs = Vec::new();
        let mut req = OpenPermission {
            permission_id: "accessibility".into(),
            target: None,
            background: true,
            settings_only: false,
        };
        let dir = Path::new("first");
        let active = reserve(&mut jobs, dir, &req).unwrap();
        let status = |jobs: &mut Vec<Arc<Job>>, req: &OpenPermission| {
            reserve(jobs, dir, req).err().unwrap().status()
        };
        assert_eq!(status(&mut jobs, &req), StatusCode::ACCEPTED);
        req.background = false;
        assert_eq!(status(&mut jobs, &req), StatusCode::CONFLICT);
        req.background = true;
        req.settings_only = true;
        assert_eq!(status(&mut jobs, &req), StatusCode::CONFLICT);
        for i in 1..64 {
            reserve(&mut jobs, Path::new(&i.to_string()), &req).unwrap();
        }
        let extra = Path::new("extra");
        assert_eq!(
            reserve(&mut jobs, extra, &req).err().unwrap().status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        *jobs[1].result.lock() = Some((Instant::now(), json!({})));
        reserve(&mut jobs, extra, &req).unwrap();
        assert_eq!(jobs.len(), 64);
        assert!(Arc::ptr_eq(&jobs[0], &active));
        *active.result.lock() = Some((Instant::now() - Duration::from_secs(121), json!({})));
        let next = reserve(&mut jobs, dir, &req).unwrap();
        assert_ne!(active.id, next.id);
        assert!(!jobs.iter().any(|j| j.id == active.id));
    }
}
