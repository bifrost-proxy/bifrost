//! Only one file-backed alert per delivery ID. Never merge a retry into
//! a different callback batch. Normal progress keeps the bounded debounce.
use super::super::{now_ms, SharedImGatewayService};
use super::callbacks::{
    dispatch_manager_callback_turn_with_mailbox, CallbackBucketKey, CallbackTurnOutcome as Outcome,
    MailboxCallbackNotice,
};
use crate::im_gateway::{mail_delivery::Lease, MailboxReadOutcome};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

const MAX_ACTIVE_SESSIONS: usize = 4;

pub(super) fn wake(service: &SharedImGatewayService) {
    service.mail_wake.notify_one();
}

pub(in crate::handlers::im_gateway) fn start(service: &SharedImGatewayService) {
    let weak = Arc::downgrade(service);
    let wake = service.mail_wake.clone();
    tokio::spawn(async move {
        let mut next_cleanup = 0;
        let mut running = JoinSet::new();
        let mut sessions = HashMap::new();
        loop {
            let Some(s) = weak.upgrade() else { break };
            let now = now_ms();
            if now >= next_cleanup {
                if let Err(e) = s.manager_store.expire_mail(now) {
                    tracing::warn!(error=%e,"mailbox cleanup failed");
                }
                next_cleanup = now + 60_000;
            }
            while running.len() < MAX_ACTIVE_SESSIONS {
                let busy: Vec<_> = sessions.values().map(String::as_str).collect();
                match s.manager_store.claim_available_mail(now, &busy) {
                    Ok(Some(lease)) => {
                        let service = s.clone();
                        let session = lease.session.clone();
                        let task = running.spawn(async move { process(&service, lease).await });
                        sessions.insert(task.id(), session);
                    }
                    Err(e) => {
                        tracing::warn!(error=%e,"mailbox claim failed");
                        break;
                    }
                    Ok(None) => break,
                }
            }
            drop(s);
            tokio::select! {
                Some(result) = running.join_next_with_id(), if !running.is_empty() => {
                    let id = match result {
                        Ok((id, ())) => id,
                        Err(err) => {
                            tracing::warn!(error = %err, "mailbox dispatch task stopped");
                            err.id()
                        }
                    };
                    sessions.remove(&id);
                }
                _ = wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(2)) => {},
            }
        }
    });
}

async fn dispatch(service: &SharedImGatewayService, lease: &Lease) -> Outcome {
    let Ok(MailboxReadOutcome::Found(mail)) =
        service
            .manager_store
            .read_mailbox_message(&lease.id, None, false, now_ms())
    else {
        return Outcome::Rejected;
    };
    if !super::mailbox::visible(service, &mail) {
        return Outcome::Rejected;
    }
    let route = super::mailbox::resolve_callback_route_for_session(
        service,
        &mail.provider_id,
        &mail.to_session_key,
    );
    let key = CallbackBucketKey {
        provider_id: mail.provider_id.clone(),
        parent_session_key: mail.to_session_key.clone(),
        route: route.clone(),
    };
    let mut notice = MailboxCallbackNotice::from_message(&mail);
    notice.lease = Some(lease.clone());
    dispatch_manager_callback_turn_with_mailbox(
        service,
        &key,
        &route,
        &[],
        &[notice],
        Duration::from_secs(2),
    )
    .await
}

pub(super) async fn process(service: &SharedImGatewayService, lease: Lease) {
    let work = dispatch(service, &lease);
    tokio::pin!(work);
    let outcome = loop {
        tokio::select! {
            result = &mut work => break result,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {
                if !service.manager_store.renew_mail(&lease, now_ms(), false) {
                    // Stop only the callback model. The dispatch owns its Manager
                    // session and may already be serving a queued foreground turn.
                    lease.cancelled.notify_one();
                    work.await;
                    return;
                }
            }
        }
    };
    let state = match outcome {
        Outcome::Completed => "delivered",
        Outcome::Deferred => "provider_accepted",
        Outcome::Silent => "model_handled",
        Outcome::Preempted => "retry",
        Outcome::Rejected => "failed",
        Outcome::Retryable => {
            if service.manager_store.mail_state(&lease.id).as_deref() == Some("sending") {
                "unknown"
            } else {
                "retry"
            }
        }
    };
    match service.manager_store.finish_mail(&lease, state, now_ms()) {
        Ok(true) => {
            tracing::info!(mail_id=%lease.id,attempt=lease.attempts,state,"mailbox delivery")
        }
        _ => tracing::warn!(mail_id=%lease.id,"mailbox receipt expired or unavailable"),
    }
}

#[cfg(test)]
#[path = "mail_replay_tests.rs"]
mod tests;
