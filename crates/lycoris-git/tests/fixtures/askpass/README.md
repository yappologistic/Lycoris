# Askpass prompts

The exact prompt strings git and OpenSSH pass to `GIT_ASKPASS`/`SSH_ASKPASS` (with `LC_MESSAGES=C`), one per file, trailing spaces included.
They come from git's `credential.c` (`"%s for '%s': "`) and OpenSSH's `sshconnect.c` and `sshconnect2.c` (host key confirmation, key passphrase, password and keyboard-interactive authentication, security key PIN); the host key fingerprint is GitHub's published ED25519 fingerprint.
