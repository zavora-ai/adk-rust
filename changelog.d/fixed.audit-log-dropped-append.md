- **A dropped audit append no longer blocks the log** (`adk-auth`): a caller dropped while the
  store wrote its batch, such as a disconnected request, left `AuditLog` one record behind the
  store, and every later append was refused with `audit_log.seq_conflict`. The log now reloads
  its position from the store after an append that did not settle. A second writer on the same
  `log_id` is still refused.
