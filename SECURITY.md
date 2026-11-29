# Security policy

## Reporting a vulnerability

Please report security issues privately through
[GitHub Security Advisories](https://github.com/Multiplier-Labs/pagemeter/security/advisories/new),
not in public issues or pull requests. Include:

- what the issue is and what an attacker could do with it;
- the steps to reproduce it, or a proof of concept;
- the version (`pagemeter version`) and how Pagemeter is deployed.

We'll acknowledge the report within a few working days, keep you informed
while we fix it, and credit you in the advisory unless you'd rather stay
anonymous. Please give us a reasonable time to release a fix before
disclosing the issue.

## Supported versions

| Version | Supported |
|---|---|
| Latest 1.x release | Yes |
| Earlier 1.x releases | Upgrade to the latest; fixes aren't backported |
| 0.x (`pagemeter-legacy`) | No (archived) |

Pagemeter follows semantic versioning; upgrades within 1.x migrate the
database automatically.

## Scope

In scope: the server, its REST API and MCP server, the dashboard and the
tracking script. Of particular interest: anything that exposes data across
sites or users, bypasses authentication, two-factor authentication or
CSRF protection, lets visitor-supplied text run as code in the dashboard,
or stores something the privacy design says is never stored (§6 of
[the specification](docs/SPEC.md)).
