# Security policy

LOOPFIX runs inside your agent's hook pipeline and stores data about your sessions,
so we treat secret leakage, payload-driven crashes, path traversal and anything that
could block an agent unboundedly as security issues.

Please report vulnerabilities privately via GitHub Security Advisories on this
repository rather than public issues. Include a minimal (redacted) payload that
reproduces the problem. See docs/privacy/README.md for the threat model.
