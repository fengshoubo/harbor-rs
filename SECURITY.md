# Security Policy

If you discover a security vulnerability in `harbor-rs`, please open a private security advisory on GitHub rather than a public issue.

## Built-in Security Guarantees
- Safe tar extraction (`data` filter): clears SUID/SGID/sticky and group/other write bits; rejects absolute paths, `..` traversal, device nodes, FIFOs, and escaping symlinks.
- `harbor view` refuses non-loopback `--host` without `--dangerously-allow-remote`.
- `harbor serve` enforces `HARBOR_API_KEY` (constant-time comparison) when binding beyond loopback.
- Read-only `/query` enforces `SELECT`/`WITH` prefixes and owner-scoped SQLite public views (`current_owner_id()`).
