# SessionStart latency

Status: Current contract

A Codex or Claude hook should reuse work when it can prove that the relevant
inputs have stayed the same. Repeated strict requests must still record a
suppression. Each new session must receive its own decision and full audit.
The owner, branch, source, expiry, policy, provenance and relevance rules
continue to apply. Capture, extraction and the host output formats are unchanged.

On Unix a local helper can keep the SQLCipher connection and the last retrieval
in memory for successive vector-disabled hooks. It starts on demand and exits
after five idle minutes. It requires a private local data directory. Unsupported
hosts, manual/debug/forced invocations and unavailable helpers use the existing
in-process path. Any error after accepting a request must be visible. Retrying a
partially delivered emission could accidentally suppress it.

Measure the Rust work, local transport and whole child process separately.
Target sub-millisecond reuse where possible. Preserve full synchronous audit
durability for new sessions even when it sets a higher floor. Verify byte
identity for like requests and exercise writes, expiration, source changes,
different sessions, host isolation and restart before accepting a speedup.
