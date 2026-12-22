- **Verifying a signed audit log takes time in proportion to its length** (`adk-auth`):
  `signed_audit::verify` rebuilt the Merkle tree for every checkpoint, so a log with a
  checkpoint per record took four times as long each time it doubled. One pass over the
  records now yields every checkpoint's root. The checks and their results are unchanged.
