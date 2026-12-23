use super::*;

const SECRET: &str = "sk-testFAKE1234567890abcdef";
const COMMIT: &str = "87da39b7c0ffee1234567890abcdef1234567890";

fn search(conn: &Connection, query: &str) -> Vec<RawMessage> {
    search_raw_messages(
        conn,
        &RawSearchRequest {
            query: query.to_string(),
            project: Some("/proj".to_string()),
            branch: None,
            role: None,
            limit: 10,
            offset: 0,
            since_epoch: None,
            until_epoch: None,
        },
    )
    .unwrap()
}

#[test]
fn recall_redacts_credentials_and_keeps_the_stored_row() {
    let conn = setup_conn();
    let content = format!("deploy {COMMIT} with OPENAI_API_KEY={SECRET} today");
    for _ in 0..2 {
        // The second insert must still deduplicate against the original text.
        insert_raw_message(
            &conn,
            "s1",
            "/proj",
            ROLE_USER,
            &content,
            SOURCE_HOOK,
            None,
            None,
        )
        .unwrap();
    }

    let hits = search(&conn, "deploy");
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].content,
        format!("deploy {COMMIT} with OPENAI_API_KEY=[REDACTED] today")
    );

    let stored: String = conn
        .query_row("SELECT content FROM raw_messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, content);
}

#[test]
fn session_samples_redact_a_credential_cut_by_the_preview_limit() {
    let conn = setup_conn();
    let content = format!("{} {SECRET}", "word ".repeat(38));
    insert_raw_message(
        &conn,
        "s1",
        "/proj",
        ROLE_USER,
        &content,
        SOURCE_HOOK,
        None,
        None,
    )
    .unwrap();

    let sessions = list_sessions(
        &conn,
        &RawSessionQuery {
            sample_user_messages: 1,
            ..RawSessionQuery::default()
        },
    )
    .unwrap();
    let samples = format!("{sessions:?}");
    assert!(!samples.contains("sk-test"), "{samples}");
}
