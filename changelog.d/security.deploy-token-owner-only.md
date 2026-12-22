- **The deploy token file is readable by its owner only** (`adk-deploy`): on Unix
  `DeployClientConfig::save` writes it with mode `0600` and narrows an existing file.
