# Contributing to Pagemeter

Thanks for your interest! Pagemeter 0.2 is being built against
[docs/SPEC.md](docs/SPEC.md). Read it before you start, and open an issue
before large changes.

## Clean-room rule

Pagemeter is an original implementation. When working on it, **do not read,
copy, translate or consult the source code of other web analytics products**,
including the archived Pagemeter 0.1 and GoatCounter. That covers code,
schemas, parameter lists, signature tables, tracking scripts and test fixtures.

Allowed inputs are the specification, public standards (RFCs, WHATWG/W3C,
IANA), public vendor documentation and general programming knowledge. Data
lists (bot signatures, tracking parameters, referrer names) are compiled
independently, and each one cites its sources in a comment.

By opening a pull request, you confirm that your contribution follows this
rule.

## Licensing of contributions

Contributions are accepted under the project's licence, MIT OR Apache-2.0
(inbound = outbound). There is no CLA. Every source file starts with:

```
// SPDX-License-Identifier: MIT OR Apache-2.0
```
