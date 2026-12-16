### Improved

- Server repositories now run Git commands in parallel, stream large files, cancel operations, and handle password, passphrase, and signing prompts over a single SSH session. Servers no longer need SFTP enabled, Unix socket forwarding allowed, or MaxSessions set to 10 or more.
- Reading **Working Copy** status, loading large diffs, highlighting changed words, and staging, unstaging, or discarding selected lines are faster and use less memory.
- In local repositories, Git prompts for passwords, key passphrases, commit signing, and editors now use a bundled native helper instead of system Perl. Cancelling a local Git command also terminates its child processes.
