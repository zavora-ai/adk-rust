- **Budgeted runs no longer hash their history at every call** (`adk-core`): a model call's
  input digest is computed only when the scope has a `ReceiptSink` or a `DecisionTurn` reads
  the receipt, and is streamed into SHA-256 without a copy of the request. A call metered for a
  budget or spend ledger alone attaches a receipt without `inputDigest`.
