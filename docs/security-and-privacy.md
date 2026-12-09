# Security and privacy

Developer operational history inherently touches internal infrastructure details: directory structures, hostnames, ports, container names, and command arguments. Menvane is engineered with strict local boundaries, input sanitization, and an append-only event log to protect sensitive information.

---

## 1. Core Principles

- **Local by default:** The daemon, web UI, database, and IPC socket run exclusively on the developer's local machine; the web server binds strictly to `127.0.0.1`.
- **No telemetry:** Menvane sends no telemetry, error reports, usage metrics, or events to external cloud services.
- **Explicit model endpoints:** Menvane does not bundle internal model weights. Inference requests are sent solely to endpoints configured in Settings. When using a local model runner (such as `llama.cpp` on `127.0.0.1`), model traffic never leaves the local machine.

---

## 2. Network, Web UI, and MCP HTTP Protections

The web interface and MCP HTTP endpoint (default port `7710`) incorporate safeguards against unauthorized access from local or browser environments:

### 2.1 Loopback only and no auth
The daemon's web server binds strictly to the loopback interface (`127.0.0.1`). Because all access is strictly local to the machine, the server requires no external authentication tokens, API keys, or session cookies.

### 2.2 DNS rebinding and Origin validation
Malicious websites can attempt DNS rebinding or cross-origin requests to access local daemon services:
- **Host header validation:** Every incoming request must specify a loopback `Host` header (`127.0.0.1:{port}`, `localhost:{port}`, or `[::1]:{port}`). All other hostnames are rejected with HTTP 403 Forbidden.
- **Origin header validation:** If an `Origin` header is present on any request, its host must resolve strictly to `127.0.0.1`, `localhost`, or `[::1]`. Requests from external web origins (such as `http://evil.example`) receive HTTP 403 Forbidden. Direct requests without an `Origin` header (from local CLI tools, hooks, or agent MCP HTTP clients) are allowed.

### 2.3 CSRF defense
All state-modifying web UI and API requests (POST, PUT, DELETE) require a `Content-Type: application/json` header, preventing simple HTML form-based submission attacks.

### 2.4 Payload limits
HTTP request bodies are capped at 10 MB (`MAX_BODY = 10 << 20`) to prevent denial-of-service and RAM exhaustion from unbounded uploads.

---

## 3. IPC Security (UNIX Domain Socket)

Agent runtime hooks communicate with the Menvane daemon over a local UNIX domain socket (`~/.local/state/menvane/menvane.sock`, or custom `MENVANE_SOCKET`):

- Standard filesystem permissions restrict access exclusively to the daemon's user.
- The hook client accepts at most 16 MB of input on stdin (`MAX_STDIN = 16 << 20`).
- Errors during hook execution are written to a dedicated log (`hook.log`, moved aside to `hook.log.old` once it passes 1 MB) rather than polluting the agent's interactive terminal output.

---

## 4. Secret Sanitization and Data Isolation

### 4.1 Ingest redaction
Before storing captured transcript events in `events.db`, `capture.redact_patterns` scans and redacts values written as `api_key`, `token`, `password` or `secret` followed by `:` or `=`, and `sk-` tokens (e.g., `sk-[A-Za-z0-9_-]+`). Matches are replaced with `[REDACTED]`. The patterns are configurable, so they cover only what they match.

### 4.2 Folder-level exclusion (`.menvaneignore`)
A folder can exclude its sessions with a `.menvaneignore` file in it. Each line is a glob matched against the absolute path of the folder the session was opened in. Blank lines and lines starting with `#` are ignored:

```gitignore
# sessions opened under these folders are never captured
**/confidential/**
/home/me/clients/**
```

When a session's folder matches a line of its `.menvaneignore` or a pattern of `capture.ignore_paths`, all session events are discarded prior to database insertion.

### 4.3 Prompt isolation and anti-echo filtering
During transcript reading, Menvane strips previously injected context delimiters (`<menvane-episodes>...</menvane-episodes>` and `<menvane-related-episodes>...</menvane-related-episodes>`), test harness tags (such as `<ADDITIONAL_METADATA>` and `<INSTRUCTIONS>`), and injection markers. This prevents delivered episodes from being captured and cyclically reinforced as new operational knowledge.

### 4.4 Context identity
A session's project comes from its folder only: the `.menvane.toml` marker found going up from it, or the git repository's root commit. The `origin` remote URL is read only to derive the display name. Git is run locally to read them. Nothing is fetched and no remote is contacted.

---

## 5. Auditing and Reversal

- **Append-only event log:** The raw event log in `events.db` only grows: captured events are inserted and never edited.
- **Local data:** Captured events, episodes and deliveries live in `events.db`; deleting or moving that file removes them. Logs stay in the state directory.
