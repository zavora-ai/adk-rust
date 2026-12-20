- **Computer use tools take the desktop lane** (`adk-computer-use`): every member of
  `ComputerUseToolset` but `wait` names the `desktop` resource lane (`COMPUTER_LANE`), so two
  sessions driving one desktop act one at a time. `with_resource_lane` names another lane and
  `without_resource_lane` takes none.
