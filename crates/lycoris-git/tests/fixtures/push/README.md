# Push output samples

Each case is the stdout and stderr of `git push --porcelain --progress`, read by
`tests/it/sync.rs` through `PushOutcome::parse`.

- `non_fast_forward`, `stale_lease`, `pre_receive_hook`, `local_pre_push` and
  `pushed_new_branch` follow output captured from git 2.56 against local bare repositories
  (the remote URL rewritten to a GitHub one, the hook texts shortened).
- `protected_branch` (GH006), `repository_rules` (GH013), `workflow_scope` and
  `push_protection` are written from GitHub's documentation of these refusals: write calls
  are never made against GitHub to record fixtures. The secret location in
  `push_protection` is invented.
- `push_protection_links` is the same refusal with the parts `detected_secrets` reads:
  the secret block is the sample on GitHub's page "Working with push protection from the
  command line" (header `—— GitHub Personal Access Token ——…`, `locations:`, `- commit:`,
  `path:` lines, quoted verbatim for the first two locations), a second block with a path
  that has a space, and the unblock link in the form
  `https://github.com/OWNER/REPO/security/secret-scanning/unblock-secret/ID`. The page shows no
  sample of the link line: its wording here follows what GitHub prints (not verifiable from
  the docs), and the parser only relies on the link's path. The id is invented.
- `private_email` is GH007. GitHub's docs describe the block ("Block command line
  pushes that expose my email") without a sample; the text follows what GitHub prints
  (`GH007: Your push would publish a private email address.`, `push declined due to email
  privacy restrictions`) and could not be checked against the docs.
