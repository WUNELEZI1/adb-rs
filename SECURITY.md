# Security Policy

## Supported versions

Only the latest commit on `main` is supported.

## Reporting a vulnerability

Please **do not** open a public issue for security problems. Report them privately via
GitHub Security Advisories ("Security" tab → "Report a vulnerability"), or by email to the
maintainer listed on the GitHub profile.

Please include:

- A description of the issue and its impact.
- Steps to reproduce, including device/OS versions.
- Any captured traffic (redact keys and serial numbers).

You can expect an acknowledgement within a few days. Once a fix is available, a coordinated
disclosure date will be agreed.

## Notes on the threat model

- ADB authentication keys are stored on disk in the standard ADB formats. Protect them like any
  private key (`%USERPROFILE%\.android\adbkey`).
- The local server listens on `127.0.0.1:5037` by default and does not authenticate local clients;
  this matches the official adb behaviour and is not considered a vulnerability.
- Wireless pairing (`pair`) uses TLS 1.3 + SPAKE2 and is bound to the 6-digit code. Do not pair on
  untrusted networks.
