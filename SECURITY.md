# Security Policy

**Maintainer:** Chaitanya Bharath Gopu (First Name: Chaitanya Bharath, Last Name: Gopu)

Please report security vulnerabilities privately through GitHub: open this repository's **Security** tab and choose **Report a vulnerability** ([direct link](https://github.com/gchaitanyabharath9/ollama-router/security/advisories/new)). Please do not open a public issue for a suspected vulnerability.

## Security scanning

Last scan: 2026-12-29, on the default branch. A scan finds known patterns; it does not show that the code has no flaws.

Tools run:

- Gitleaks and TruffleHog (secrets, full history)
- Trivy and OSV-Scanner (dependencies and configuration)
- Semgrep `p/default` (static analysis)
- `cargo audit`, `cargo deny`, `cargo clippy` (Rust)
- GitHub Dependabot, secret scanning and code scanning

Known open items:

- Open code scanning alerts, where present, are OpenSSF Scorecard project-practice checks (review, maintenance age, fuzzing, SAST, badge), not code vulnerabilities.

Not run: LLM red-team tools, SonarQube, SpotBugs, OWASP Dependency-Check, container image scans.
