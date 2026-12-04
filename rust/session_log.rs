
//! Session ingress ingestion assembly.
//!
//! The four network entry points — `appendSessionLog`, `getSessionLogs`,
//! `getSessionLogsViaOAuth` and `getTeleportEvents` — are owned by
//! [`crate::api`] behind its `SessionIngressTransport` seam. This module owns
//! the `sessionStorage.ts` half that consumes them: the v1-ingress persistence
//! gate and `hydrateRemoteSession`'s transcript materialization.

use serde_json::Value;

/// `sessionStorage.ts:1373-1382`: the v1 Session Ingress append path runs only
/// when `ENABLE_SESSION_PERSISTENCE` is truthy and `hydrateRemoteSession` has
/// set a non-empty ingress URL.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_persist_session_log(
    enable_session_persistence: bool,
    remote_ingress_url: Option<&str>,
) -> bool {
    enable_session_persistence && remote_ingress_url.is_some_and(|url| !url.is_empty())
}

/// `hydrateRemoteSession` (`sessionStorage.ts:1657-1663`): one compact JSON
/// object per line, with a trailing newline after every entry including the
/// last. An empty log list produces an empty body, which truncates the file.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn transcript_log_jsonl(entries: &[Value]) -> String {
    let mut jsonl = String::new();
    for entry in entries {
        let Ok(line) = serde_json::to_string(entry) else {
            continue;
        };
        jsonl.push_str(&line);
        jsonl.push('\n');
    }
    jsonl
}

/// The observable result of `hydrateRemoteSession`: the transcript file body
/// plus legacy's `remoteLogs.length > 0` return (`sessionStorage.ts:1677`).
/// A failed fetch (`None`) is legacy's `|| []`, not a failure signal.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HydratedRemoteSession {
    pub content: String,
    pub hydrated: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn hydrate_remote_session(logs: Option<&[Value]>) -> HydratedRemoteSession {
    let entries = logs.unwrap_or_default();
    HydratedRemoteSession {
        content: transcript_log_jsonl(entries),
        hydrated: !entries.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{BTreeMap, VecDeque},
        sync::Mutex,
        time::Duration,
    };

    use serde_json::json;

    use super::*;
    use crate::api::{
        IngressResponse, SessionIngressState, SessionIngressTransport, append_session_log,
        get_session_logs, get_session_logs_via_oauth, get_teleport_events,
    };

    #[derive(Default)]
    struct Recorder {
        gets: Mutex<Vec<(String, BTreeMap<String, String>, Vec<(String, String)>)>>,
        puts: Mutex<Vec<(String, BTreeMap<String, String>, Value)>>,
        get_results: Mutex<VecDeque<std::result::Result<IngressResponse, String>>>,
        put_results: Mutex<VecDeque<std::result::Result<IngressResponse, String>>>,
        sleeps: Mutex<Vec<Duration>>,
    }

    impl SessionIngressTransport for Recorder {
        fn put_json(
            &self,
            url: &str,
            headers: &BTreeMap<String, String>,
            body: &Value,
        ) -> std::result::Result<IngressResponse, String> {
            self.puts
                .lock()
                .unwrap()
                .push((url.to_owned(), headers.clone(), body.clone()));
            self.put_results
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted put response")
        }

        fn get_json(
            &self,
            url: &str,
            headers: &BTreeMap<String, String>,
            query: &[(String, String)],
        ) -> std::result::Result<IngressResponse, String> {
            self.gets
                .lock()
                .unwrap()
                .push((url.to_owned(), headers.clone(), query.to_vec()));
            self.get_results
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted get response")
        }

        fn sleep(&self, delay: Duration) {
            self.sleeps.lock().unwrap().push(delay);
        }
    }

    fn response(status: u16, body: Value) -> IngressResponse {
        IngressResponse {
            status,
            headers: BTreeMap::new(),
            body,
        }
    }

    #[test]
    fn session_log_persist_gate_requires_env_and_ingress_url() {
        assert!(should_persist_session_log(true, Some("https://ingress")));
        assert!(!should_persist_session_log(false, Some("https://ingress")));
        assert!(!should_persist_session_log(true, None));
        assert!(!should_persist_session_log(true, Some("")));
    }

    #[test]
    fn session_log_hydration_writes_one_object_per_line() {
        let entries = vec![json!({"uuid": "u1"}), json!({"type": "summary"})];
        assert_eq!(
            transcript_log_jsonl(&entries),
            "{\"uuid\":\"u1\"}\n{\"type\":\"summary\"}\n"
        );
        assert_eq!(
            hydrate_remote_session(Some(&entries)),
            HydratedRemoteSession {
                content: "{\"uuid\":\"u1\"}\n{\"type\":\"summary\"}\n".to_owned(),
                hydrated: true,
            }
        );
    }

    #[test]
    fn session_log_hydration_treats_missing_remote_as_empty() {
        let empty = hydrate_remote_session(None);
        assert_eq!(empty.content, "");
        assert!(!empty.hydrated);
        let empty = hydrate_remote_session(Some(&[]));
        assert_eq!(empty.content, "");
        assert!(!empty.hydrated);
    }

    #[test]
    fn session_log_append_continues_the_last_uuid_chain() {
        let transport = Recorder::default();
        transport
            .put_results
            .lock()
            .unwrap()
            .extend([Ok(response(200, json!({}))), Ok(response(201, json!({})))]);
        let mut state = SessionIngressState::new();
        assert!(append_session_log(
            &transport,
            &mut state,
            "sess",
            &json!({"uuid": "u1", "type": "user"}),
            "https://ingress",
            "jwt",
            false,
        ));
        assert!(append_session_log(
            &transport,
            &mut state,
            "sess",
            &json!({"uuid": "u2", "type": "assistant"}),
            "https://ingress",
            "jwt",
            false,
        ));
        assert_eq!(state.last_uuid("sess"), Some("u2"));
        let puts = transport.puts.lock().unwrap();
        assert_eq!(puts[0].0, "https://ingress");
        assert_eq!(
            puts[0].1.get("Authorization").map(String::as_str),
            Some("Bearer jwt")
        );
        assert_eq!(
            puts[0].1.get("Content-Type").map(String::as_str),
            Some("application/json")
        );
        assert!(!puts[0].1.contains_key("Last-Uuid"));
        assert_eq!(puts[1].1.get("Last-Uuid").map(String::as_str), Some("u1"));
        assert_eq!(puts[1].2, json!({"uuid": "u2", "type": "assistant"}));
    }

    #[test]
    fn session_log_get_reads_loglines_and_adopts_the_chain_head() {
        let transport = Recorder::default();
        transport.get_results.lock().unwrap().extend([Ok(response(
            200,
            json!({"loglines": [{"uuid": "a"}, {"type": "summary"}, {"uuid": "b"}]}),
        ))]);
        let mut state = SessionIngressState::new();
        let logs = get_session_logs(
            &transport,
            &mut state,
            "sess",
            "https://ingress",
            "jwt",
            false,
        )
        .unwrap();
        assert_eq!(
            logs,
            Some(vec![
                json!({"uuid": "a"}),
                json!({"type": "summary"}),
                json!({"uuid": "b"})
            ])
        );
        assert_eq!(state.last_uuid("sess"), Some("b"));
        let gets = transport.gets.lock().unwrap();
        assert_eq!(gets[0].0, "https://ingress");
        assert_eq!(
            gets[0].1.get("Authorization").map(String::as_str),
            Some("Bearer jwt")
        );
        assert!(gets[0].2.is_empty());
    }

    #[test]
    fn session_log_oauth_fetch_uses_the_sessions_api_url() {
        let transport = Recorder::default();
        transport
            .get_results
            .lock()
            .unwrap()
            .extend([Ok(response(404, json!({})))]);
        let mut state = SessionIngressState::new();
        let logs = get_session_logs_via_oauth(
            &transport,
            &mut state,
            "sess",
            "tok",
            "org",
            "https://api",
            false,
        )
        .unwrap();
        assert_eq!(logs, Some(Vec::new()));
        let gets = transport.gets.lock().unwrap();
        assert_eq!(gets[0].0, "https://api/v1/session_ingress/session/sess");
        assert_eq!(
            gets[0].1.get("Authorization").map(String::as_str),
            Some("Bearer tok")
        );
        assert_eq!(
            gets[0].1.get("x-organization-uuid").map(String::as_str),
            Some("org")
        );
    }

    #[test]
    fn session_log_teleport_events_follow_the_opaque_cursor() {
        let transport = Recorder::default();
        transport.get_results.lock().unwrap().extend([
            Ok(response(
                200,
                json!({
                    "data": [
                        {"event_id": "e1", "payload": {"uuid": "u1"}},
                        {"event_id": "e2", "payload": null}
                    ],
                    "next_cursor": "c1"
                }),
            )),
            Ok(response(
                200,
                json!({"data": [{"event_id": "e3", "payload": {"uuid": "u3"}}]}),
            )),
        ]);
        let events = get_teleport_events(&transport, "sess", "tok", "org", "https://api").unwrap();
        assert_eq!(
            events,
            Some(vec![json!({"uuid": "u1"}), json!({"uuid": "u3"})])
        );
        let gets = transport.gets.lock().unwrap();
        assert_eq!(
            gets[0].0,
            "https://api/v1/code/sessions/sess/teleport-events"
        );
        assert_eq!(gets[0].2, vec![("limit".to_owned(), "1000".to_owned())]);
        assert_eq!(
            gets[1].2,
            vec![
                ("limit".to_owned(), "1000".to_owned()),
                ("cursor".to_owned(), "c1".to_owned()),
            ]
        );
        assert_eq!(
            gets[0].1.get("x-organization-uuid").map(String::as_str),
            Some("org")
        );
    }
}
