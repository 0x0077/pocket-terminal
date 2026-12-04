# Security Policy

Pocket Terminal gives a phone control over a program on your computer, so security reports are taken seriously.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub: open the repository's **Security** tab and choose **Report a vulnerability**. Do not open a public issue for security problems.

Include what you found, how to reproduce it, and which version (`pocket-terminal --version`) and connection mode you used. You should get a first reply within a week.

## Scope

In scope: authentication and pairing, cross-origin access, input injection into the hosted program, rendering of terminal or transcript text in the phone app, the installer, and the release artifacts.

Out of scope: someone who already has the pairing code or QR code (it is equivalent to control by design), and traffic visible to Cloudflare in Cloudflare mode (documented in the README).

## Supported versions

Only the latest release receives fixes.
