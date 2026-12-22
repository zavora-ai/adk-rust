- **A payment that may have gone through is no longer recorded as failed** (`adk-payments`,
  `wallet`, Experimental): a rail that timed out after the money moved left the payment `failed`,
  its debit voided and its budget released, with a message asking for a new key. It is now
  `PaymentState::Uncertain`: the debit and the budget are kept, the same payment is refused under
  its own key and any other with `wallet.payment_uncertain`, and the owner gets a P2 alarm. The
  rail's statement settles it in `Wallet::reconcile`, or an owner does with
  `Wallet::resolve_uncertain`. A rail or provider says it cannot tell with category `Timeout`,
  `Cancelled` or `Internal`, or with code `wallet.outcome_unknown`.
- **Payments a stopped process was making are recovered** (`adk-payments`, `wallet`): they stayed
  `executing` for good, and every retry was told to wait. After 15 minutes
  (`WalletBuilder::interrupted_after`) they become uncertain.
  **Upgrade note:** upgrade every process that shares a wallet store together. 3.0 cannot read an
  `uncertain` row, so one that is still on it fails to list the wallet's payments.
