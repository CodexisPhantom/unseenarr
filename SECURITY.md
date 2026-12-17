# Security policy

Do not open public issues for vulnerabilities. Report them through GitHub's
private vulnerability reporting: open the repository's Security tab and choose
"Report a vulnerability". The report stays private until a fix or coordinated
disclosure is ready.

## What to include

- The Unseenarr version from `GET /api/v1/health` and the deployment details:
  Docker image tag, reverse proxy, and whether the API is exposed beyond the
  LAN.
- Steps to reproduce the issue, the impact, and any proof of concept.
- Relevant log lines with secrets removed. Never send `UNSEENARR_SECRET`, API
  keys, passwords, or proxy access logs that contain `?apikey=`.

[11-security.md](docs/11-security.md) describes the threat model and the
security assumptions.

## Supported versions

Only the latest release is supported. This project is pre-release and
maintained on a best-effort basis.
