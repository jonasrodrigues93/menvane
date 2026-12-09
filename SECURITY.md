# Security Policy

## Reporting a vulnerability

Please do not report security vulnerabilities in a public issue.

Use GitHub's private security advisory workflow for this repository when it is
available. Include the affected version or commit, the impact, reproduction
steps, and any relevant logs or proof of concept. Remove credentials and
personal data before sending a report.

If private advisories are unavailable, contact the repository maintainers
through a private GitHub message and request a security contact.

## Supported versions

Only the latest 2.x release and the `main` branch receive security fixes.

## Response

Reports are acknowledged as soon as possible, and the reporter is kept informed
until a fix is released and credited, unless they prefer to stay anonymous.

## Scope

Security reports are especially useful for vulnerabilities involving:

- capture, secret redaction, persistence, or unintended external transmission of
  prompts, answers, and session data;
- project isolation, `.menvaneignore` handling, or episodes leaking between
  projects;
- the local daemon socket or the local web UI (host checks, cross-site requests);
- unsafe changes to agent hook or plugin configuration during install or
  uninstall;
- model endpoint communication, credential handling, or proxy security;
- filesystem operations that could expose or overwrite user data unexpectedly.

For an architectural overview of Menvane's security model, secret sanitization, and local network boundaries, see [docs/security-and-privacy.md](docs/security-and-privacy.md).

Please allow reasonable time for investigation and remediation before public
disclosure.
