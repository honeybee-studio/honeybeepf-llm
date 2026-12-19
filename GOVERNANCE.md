# honeybeepf-llm Governance Model

This document outlines how we collaboratively maintain honeybeepf-llm in line with
open source best practices.

## Roles and Responsibilities

- **Maintainers**: The core team listed in `README.md`. Maintainers are
  responsible for code reviews, release planning, roadmap stewardship, and
  shepherding community contributions.
- **Contributors**: Anyone submitting issues, pull requests, documentation, or
  operational feedback. Contributors help expand the project by sharing
  real-world requirements and improvements.
- **Users and Adopters**: Practitioners running honeybeepf-llm in production or
  evaluating it in proof-of-concept environments. Their feedback informs
  prioritization decisions.

## Decision Making

We favor consensus but are pragmatic:

1. **Discussion**: Product and architectural changes begin in a GitHub Issue. Questions and early ideas can start in [GitHub Discussions](https://github.com/honeybee-studio/honeybeepf-llm/discussions) and move to an issue once there is something to decide.
2. **Implementation**: Pull requests reference the related issue. The required CI checks must pass before a merge. A maintainer reviews every pull request from a contributor. A maintainer may merge their own pull request without a second approval; another maintainer reviews it when one is available.
3. **Escalation**: If consensus is not reached, maintainers summarize the viewpoints in the issue and make a decision that keeps the project aligned with its mission.

All decisions are recorded publicly through the associated GitHub artifacts.

## Release Process

- A maintainer cuts a release by pushing a `vX.Y.Z` tag on `main` once CI is green.
- The release workflow publishes the signed container image and Helm charts to ghcr.io and creates the GitHub release.

## Community Contributions

We welcome contributions of all sizes. Contributors are encouraged to:

- Review the `CONTRIBUTING.md` guide before opening a pull request.
- Ask questions and share ideas in GitHub Discussions; report bugs and request features in Issues.

Maintainers may invite active contributors to become reviewers or maintainers (see `MAINTAINERS.md`).

## Code of Conduct

All community spaces and interactions are governed by the
[`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md). Report incidents privately as described in its Enforcement section.

## Changes to This Document

Governance updates follow the same process as other project changes—proposed via
pull request, open for community review, and merged by a maintainer once
consensus is reached.
