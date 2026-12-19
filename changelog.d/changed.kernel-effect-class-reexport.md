- **`adk_kernel::drivers::EffectClass` is `adk_core::EffectClass`** (`adk-kernel`): the type is
  re-exported from core. `EffectClass::ALL` holds ten classes in gravity order (`execute` and
  `system_change` added), and parsing an unknown class fails with
  `adk_core::UnknownEffectClass`, which converts into `KernelError::Config`. The eight existing
  classes keep their names, serde form, order and strictness.
