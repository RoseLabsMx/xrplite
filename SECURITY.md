# Security policy

XRPLite is experimental. Security fixes target the main branch. There are no supported production releases.

Use **Security → Report a vulnerability** on the hosting repository when private vulnerability reporting is available. Otherwise ask a maintainer for a private channel without disclosing details. Keep exploitable reports out of public issues and pull requests.

Include the affected revision, platform, impact, a minimal reproduction using synthetic or public data, and any known mitigation. Redact credentials, peer identities, nonpublic network addresses and filesystem paths. Never send an overlay key, database or full node log.

Treat acceptance of unsupported ledgers, inconsistent replay, resource exhaustion and unintended network exposure as security concerns. The default IPv4 listeners accept unauthenticated clients, including metrics requests when enabled. Restrict network access, use a protected gateway for public traffic and isolate experimental state from production services. For host-only use see [listener settings](docs/configuration.md#sections) and [Docker port publishing](docs/installation.md#docker-and-compose).
