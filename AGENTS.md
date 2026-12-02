# Documentation placement

- Keep the root README focused on the project overview, crate responsibilities,
  and links to crate documentation.
- Use crate READMEs for purpose, getting started, common usage, and important
  behavior or limitations relevant to their audience.
- The CLI README is for users running the binary: document flags, operational
  limits, and observable behavior. Library READMEs are for developers integrating
  the crate: explain the overall usage and configuration model.
- Put method signatures, parameter semantics, return values, and implementer
  obligations in rustdoc on the relevant API, not in README paragraphs.
- Do not add a README paragraph merely because an API changed. Describe breaking
  changes and migration steps in the PR description or release notes.
- Keep each detail in its primary documentation location. Link to it rather than
  duplicating it unless another audience needs the detail in context.
