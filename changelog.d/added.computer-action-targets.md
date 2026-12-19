- **Accessibility targets and batches for computer actuators** (`adk-core`, `adk-computer-use`,
  `adk-vision`): `ComputerAction` gains `DragPath`, `ScrollBy`, `ExtraButton`, `MoveWith` and
  `ClickTarget`, which clicks a `ScreenTarget`: an accessibility `Element { reference }`, a
  `Text { label }`, or a `Point`. `ComputerActuator` gains `supports_target` and
  `perform_batch`, which performs in order and stops at the first failure (`BatchActuation`);
  the default `supports` withholds the new kinds until an actuator performs them.
  `McpComputerActuator` performs paths with `mouse_drag`, modified moves with `mouse_move`, and
  targeted clicks with `click` (a point, or the ref of an `observe` call) or `click_text`.
  `FittedActuator` scales the new actions' points back to the full screenshot.
  `computer_actuator_conformance_tests!` (feature `conformance`) checks an actuator over a test
  environment.
