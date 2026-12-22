- `adk-surface`: a held call answered before its run has recorded it in the session runs once
  the session holds it. The answer used to start a turn that found nothing to resume, and the
  allowed call ran only with the next message. The wait covers calls beside it that are still
  running, does not delay the answer, and keeps queued messages behind the resumed call.
