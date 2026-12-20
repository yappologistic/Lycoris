# Diff corpus

Each `.diff` file is unmodified output of git 2.56.1, produced from small scripted repositories with a hermetic configuration (no user or system config, fixed identity and dates, `--default-prefix`).
The file name says which case it covers; `tests/it/corpus.rs` holds the expected parse of each.

To add a case, script it the same way (`git init`, write files, commit, then `git diff --default-prefix` with the options the case needs) and save the output byte for byte.
`.gitattributes` keeps git from converting line endings in these files.
