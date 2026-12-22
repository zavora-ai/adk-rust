- **A payment that may have gone through is no longer recorded as failed** (`adk-payments`,
  `wallet`, Experimental): a rail that timed out after the money moved left the payment `failed`,
  its debit voided and its budget released, with a message asking for a new key. It is now
  `PaymentState::Uncertain`: the debit and the budget are kept and the owner gets a P2 alarm. The
  rail's statement settles it in `Wallet::reconcile`, or an owner does with
  `Wallet::resolve_uncertain`. A rail or provider error means so unless its category refuses the
  payment or its code is `wallet.not_sent`; `Unavailable` is among them.
- **The same payment is not made twice while one has no outcome** (`adk-payments`, `wallet`): the
  same amount to the same payee with the same rail data, asked for under another key, from another
  process or by an approval, is refused with `wallet.payment_in_progress` while the first is being
  made and with `wallet.payment_uncertain` while it is uncertain. One that differs only in its rail
  data is held for the owner (`HoldReason::MayRepeat`, which names every payment it may repeat). A
  second purchase goes through once the first has settled, or 3 seconds later in another process,
  so parallel payments of one amount to one payee need their own rail data. The payee's id is
  compared without case and surrounding space.
- **A payment confirmed as paid after it had been uncertain is not repeated without the owner**
  (`adk-payments`, `wallet`): the caller never got an answer and may ask again, so the next same
  payment is held until the owner approves one. `wallet_status` lists such payments as `confirmed`.
  The same holds for a payment whose caller gave up after the rail had answered, as when a slow
  store or audit trail outlasts the tool's timeout.
- **A refusal because the same payment has just settled says how long to wait** (`adk-payments`,
  `wallet`): `retry_after` is 3 seconds. Instances that share a wallet and make the same payment
  over and over give each its own rail data, or one of them can be refused for as long as another
  keeps paying.
- **The owner is told what a held payment may repeat** (`adk-payments`, `wallet`): the confirmation
  request of `wallet_pay` lists the payments as `mayRepeat`, so an approval of the same arguments
  given earlier does not answer it, and neither does an answer over A2A to the question before the
  call. A payment an approver edits is asked about in the same way when it may repeat another.
- **A payment over a limit is made once a person has approved it** (`adk-payments`, `wallet`): where
  every `wallet_pay` is confirmed before it runs and the approvals are kept in a store, as on a site
  whose running costs are at "Act with approval", the approval was used up before the wallet asked,
  and the payment stayed held however often it was approved. The answer of `wallet_pay` names the
  limit as `overLimit`.
- **Payments a caller or a stopped process gave up on are recovered** (`adk-payments`, `wallet`):
  they stayed `executing` for good, and every retry was told to wait. They become uncertain at once
  when the caller gives up, and after `WalletBuilder::interrupted_after` (15 minutes) when the
  process stopped.
- **The wallet keeps track of money when a store or provider fails** (`adk-payments`, `wallet`): a
  settled payment the store did not record is recorded once the store answers and is spent once,
  and `Wallet::reconcile` asks again for the debit of a failed payment that was not returned,
  whenever it was made, and reports it. `Wallet::resolve_uncertain` does not take `NotPaid` for a
  payment the same process is still making.
- **`wallet.ap2.not_settled` is `Forbidden` instead of `Unavailable`** (`adk-payments`, `wallet`):
  the merchant answered that nothing was paid, so the payment is recorded as failed. The error is no
  longer retryable and its HTTP status is 403 instead of 503.
- **`wallet_status` lists uncertain payments** (`adk-payments`, `wallet`), and the website shows
  them with the held ones (`adk-website`).
  **Upgrade note:** upgrade every process that shares a wallet store together. 3.0 cannot read an
  `uncertain` row or a `may_repeat` hold, so one that is still on it fails to list the wallet's
  payments, and it does not compare its payments with those of the others.
