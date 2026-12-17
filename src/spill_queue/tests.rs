use std::sync::{Arc, Barrier};

use super::*;

fn queue(label: &str) -> Result<(crate::db::test_support::ScopedTestDataDir, SpillQueue)> {
    let data_dir = crate::db::test_support::ScopedTestDataDir::new(label);
    let queue = SpillQueue::new(data_dir.path.join("capture-spill.jsonl"))?;
    Ok((data_dir, queue))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    id: usize,
    retry: SpillRetry,
}

#[test]
fn bounded_spill_retries_rotate_persist_and_quarantine_encrypted_payloads() -> Result<()> {
    let (_dir, queue) = queue("spill-retries")?;
    std::env::set_var("REMEM_CIPHER_KEY", format!("v2:{}", "1".repeat(64)));
    for id in 0..=BATCH_SIZE {
        let line = crate::db::spill_crypto::encode_json_line(&Record {
            id,
            retry: SpillRetry::default(),
        })?;
        if id == BATCH_SIZE {
            // Interrupted final append with no trailing newline.
            queue.append_bytes(line.as_bytes())?;
        } else {
            queue.append_line(line.as_bytes())?;
        }
    }
    let mut seen = Vec::new();
    let mut run = |now| -> Result<usize> {
        let claim = queue
            .claim(Duration::from_secs(60))?
            .context("active queue")?;
        let batch = claim.read_batch()?;
        claim.replay_batch(
            &batch,
            now,
            crate::db::spill_crypto::decode_json_line::<Record>,
            |r| &mut r.retry,
            |r| {
                seen.push(r.id);
                anyhow::ensure!(r.id != 0, "persistently missing input");
                Ok(true)
            },
        )
    };
    assert_eq!(run(100)?, BATCH_SIZE - 1);
    let pending = std::fs::read_to_string(&queue.active_path)?;
    assert_eq!(pending.lines().count(), 2);
    assert!(!pending.contains("attempts"));
    assert_eq!(run(101)?, 1, "the untouched tail goes first");
    for time in [159, 160, 279, 280, 519, 520, 999, 1000] {
        assert_eq!(run(time)?, 0);
    }
    assert_eq!(seen.iter().filter(|&&id| id == 0).count(), 5);
    assert_eq!(seen[BATCH_SIZE], BATCH_SIZE);
    assert!(queue.claim(Duration::from_secs(60))?.is_none());
    let dead = std::fs::read_to_string(queue.dead_letter_path())?;
    assert_eq!(dead.lines().count(), 1);
    assert!(dead.contains("remem-spill-v1"));
    assert!(!dead.contains("attempts"));
    let record = crate::db::spill_crypto::decode_json_line::<Record>(dead.trim())?;
    assert_eq!((record.id, record.retry.attempts), (0, MAX_ATTEMPTS));
    for entry in std::fs::read_dir(queue.active_path.parent().unwrap())? {
        assert!(!entry?.file_name().to_string_lossy().contains(".replay-"));
    }
    Ok(())
}

#[test]
fn spill_corrupt_bytes_and_retries_do_not_consume_neighbors() -> Result<()> {
    let (_dir, queue) = queue("spill-invalid-utf8")?;
    queue.append_line(&[0xff])?;
    queue.append_line(b"valid")?;
    let claim = queue.claim(Duration::from_secs(60))?.unwrap();
    assert_eq!(claim.read_batch()?, "valid\n");
    claim.finish()?;
    assert_eq!(std::fs::read(queue.dead_letter_path())?, [0xff, b'\n']);
    assert!(!queue.active_path.exists());
    Ok(())
}

#[test]
fn torn_last_record_does_not_swallow_live_appends_or_restored_claims() -> Result<()> {
    let (_dir, queue) = queue("spill-partial-append")?;
    queue.append_bytes(b"interrupted")?;
    queue.append_line(b"live")?;
    let claim = queue.claim(Duration::from_secs(60))?.unwrap();
    queue.append_bytes(b"also-interrupted")?;
    claim.restore()?;
    assert_eq!(
        std::fs::read_to_string(&queue.active_path)?,
        "also-interrupted\ninterrupted\nlive\n"
    );
    Ok(())
}

#[test]
fn append_after_claim_survives_claim_completion() -> Result<()> {
    let (_data_dir, queue) = queue("spill-queue-append-after-claim")?;
    queue.append_line(b"claimed-a")?;
    let claim = queue
        .claim(Duration::from_secs(60))?
        .context("active queue should be claimable")?;
    queue.append_line(b"new-b")?;

    claim.finish()?;

    assert_eq!(std::fs::read_to_string(&queue.active_path)?, "new-b\n");
    assert!(!claim.path().exists());
    Ok(())
}

#[test]
fn concurrent_claimers_only_one_owns_active_spill() -> Result<()> {
    let (_data_dir, queue) = queue("spill-queue-concurrent-claim")?;
    queue.append_line(b"only-once")?;
    let barrier = Arc::new(Barrier::new(3));
    let handles = (0..2)
        .map(|_| {
            let queue = queue.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || -> Result<Option<SpillClaim>> {
                barrier.wait();
                queue.claim(Duration::from_secs(60))
            })
        })
        .collect::<Vec<_>>();
    barrier.wait();
    let mut claims = handles
        .into_iter()
        .map(|handle| handle.join().expect("claim thread should not panic"))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();

    assert_eq!(claims.len(), 1);
    claims.pop().unwrap().restore()?;
    assert_eq!(std::fs::read_to_string(&queue.active_path)?, "only-once\n");
    Ok(())
}

#[test]
fn dead_letter_lines_do_not_rejoin_live_queue() -> Result<()> {
    let (_data_dir, queue) = queue("spill-queue-dead-letter")?;
    queue.append_line(b"claimed-a")?;
    let claim = queue
        .claim(Duration::from_secs(60))?
        .context("active queue should be claimable")?;
    queue.append_line(b"new-b")?;
    claim.dead_letter_line(b"poison")?;
    writeln!(claim.retry_file()?, "retryable-a")?;

    claim.finish()?;

    assert_eq!(
        std::fs::read_to_string(&queue.active_path)?,
        "new-b\nretryable-a\n"
    );
    assert_eq!(
        std::fs::read_to_string(queue.dead_letter_path())?,
        "poison\n"
    );
    Ok(())
}

#[test]
fn drop_restores_unsettled_claim_to_live_queue() -> Result<()> {
    let (_data_dir, queue) = queue("spill-queue-drop-restore")?;
    queue.append_line(b"claimed-a")?;
    {
        let claim = queue
            .claim(Duration::from_secs(60))?
            .context("active queue should be claimable")?;
        assert!(!queue.active_path.exists());
        assert!(claim.path().exists());
    }
    assert_eq!(std::fs::read_to_string(&queue.active_path)?, "claimed-a\n");
    Ok(())
}

#[test]
fn failed_claim_records_merge_without_overwriting_new_appends() -> Result<()> {
    let (_data_dir, queue) = queue("spill-queue-failed-merge")?;
    queue.append_line(b"claimed-a")?;
    let claim = queue
        .claim(Duration::from_secs(60))?
        .context("active queue should be claimable")?;
    queue.append_line(b"new-b")?;
    writeln!(claim.retry_file()?, "failed-a")?;

    claim.finish()?;

    assert_eq!(
        std::fs::read_to_string(&queue.active_path)?,
        "new-b\nfailed-a\n"
    );
    Ok(())
}

#[test]
fn stale_orphan_claim_is_restored() -> Result<()> {
    let (_data_dir, queue) = queue("spill-queue-orphan")?;
    let orphan = queue
        .active_path
        .with_file_name("capture-spill.replay-99999999-0-0.jsonl");
    std::fs::create_dir_all(orphan.parent().context("orphan path should have parent")?)?;
    std::fs::write(&orphan, "orphan-a\n")?;

    assert_eq!(queue.restore_orphaned_claims(Duration::ZERO)?, 1);
    assert_eq!(std::fs::read_to_string(&queue.active_path)?, "orphan-a\n");
    assert!(!orphan.exists());
    Ok(())
}

#[test]
fn old_dead_claim_is_restored_after_minimum_age() -> Result<()> {
    let (_data_dir, queue) = queue("spill-queue-old-dead-orphan")?;
    let orphan = queue
        .active_path
        .with_file_name("capture-spill.replay-99999999-0-0.jsonl");
    std::fs::create_dir_all(orphan.parent().context("orphan path should have parent")?)?;
    std::fs::write(&orphan, "orphan-a\n")?;

    assert_eq!(queue.restore_orphaned_claims(Duration::from_secs(60))?, 1);
    assert_eq!(std::fs::read_to_string(&queue.active_path)?, "orphan-a\n");
    assert!(!orphan.exists());
    Ok(())
}

#[cfg(not(unix))]
#[test]
fn non_unix_process_liveness_uses_age_only_fallback() {
    assert!(!process_alive(i64::from(std::process::id())));
}
