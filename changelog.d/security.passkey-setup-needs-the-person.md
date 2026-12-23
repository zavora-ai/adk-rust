- **Setting up a passkey needs the person.** A passkey answers "Confirm it's you", so setting one
  up now needs more than the credential the home is opened with
  ([guide](docs/official_docs/surfaces/phone.md#setting-up-a-passkey)):

  | Where | What it needs |
  |---|---|
  | The web home | A code from the new `adk-rust pair --kind computer`, run in a terminal on the kernel's own computer |
  | A phone | A pairing code from `adk-rust pair --kind phone` in that terminal, or one the home issued and you confirmed with your passkey on this computer |

  A phone paired without either answers low- and medium-risk decisions. Passkeys already set up
  keep working; remove any you do not recognise under **Memory & rules**. Setting up or removing a
  passkey is recorded before it takes effect, and is not made when it cannot be recorded. A
  removed passkey stays removed.
- `adk-kernel`: `PairingCode`, `DeviceRecord`, `IssueCode` and `IssuedCode` carry `presence`,
  whether the person was there when the code was issued, and the `pairing.issue` record names it.
  `DeviceKind::Computer`, `Pairing::confirm_code`, `Pairing::check_computer_code` and
  `Pairing::use_computer_code` are new, and so is `DeviceStore::put_attachment_if_present`, which
  a store of your own that keeps attachments should implement as one atomic write.
