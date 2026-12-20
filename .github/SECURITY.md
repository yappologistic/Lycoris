# Security policy

## Reporting a vulnerability

Report security problems privately, through GitHub's private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**, or go straight to <https://github.com/yappologistic/Lycoris/security/advisories/new>.

Do not open a public issue, pull request or comment for a vulnerability, and do not include its details in one.

Lycoris runs git for you, keeps your GitHub tokens and renders content from repositories and from GitHub, so these are in scope in particular:

- a token or credential that leaks into a file, a log, a command line or a request to the wrong host;
- a repository, a diff, a Markdown document or an API response that makes Lycoris run a program, write outside the repository or contact a host it should not;
- a way around a confirmation that protects your work, such as a force push or a discard.

## What to include

- the version or commit of Lycoris, your distribution and whether the session is Wayland or X11;
- what an attacker can do, and what they need for it (a crafted repository, a pull request, a network position);
- the steps to reproduce it, with a small test repository or file when that helps;
- any logs or screenshots, with tokens and personal data removed.

## What to expect

Lycoris is maintained by one person, and reports are handled on a best-effort basis.
You can expect an acknowledgement within about a week, and an honest answer on whether the report is accepted and what happens next.
Please give the maintainer a reasonable time to fix the problem before you publish anything about it.
You will be credited in the advisory unless you ask not to be.

## Supported versions

Until 1.0, only the latest commit on `main` is supported.
Fixes are not backported to earlier commits or tags.
