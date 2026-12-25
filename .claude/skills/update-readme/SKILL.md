---
name: update-readme
description: >-
  Reconcile README.md with the documentation site and the specification guide
  with the shipped binary and code when those maintained surfaces change.
allowed-tools: Read, Write, Edit, Glob, Grep, Bash
---

# Update README and SPEC

Read the documentation-site concepts and navigation, the shipped CLI behavior and code, and the current maintained targets. Apply the task directly when it needs one session; use CAFleet for independent delegated review when the task calls for it. An assigned member performs its own scoped work within the existing team.

## README structure

Retain the title, demo, pitch, Install, Documentation and License. Sync the pitch with the site hero and the install steps with Quickstart. Update links when the release assets, first-fleet guide, site landing page or specification move. Let the release assets list platforms and the site navigation list sections.

## SPEC maintenance

Apply [documentation ownership and update order](../../rules/documentation-maintenance.md#documentation-owners-and-update-triggers). Use [the specification guide](../../../spec/SPEC.md) to locate the Lean contracts and release inputs. Compare the shipped binary and code with the applicable declarations and executable inputs. Route any discrepancy through the design workflow before changing the contract or its implementation.

Preserve numbered navigation and link each guide entry to its fully qualified declaration. Verify section links and run the proof and corresponding runtime checks for contract changes. Report the focused validation performed and material limitations. Write all maintained artifacts in English.
