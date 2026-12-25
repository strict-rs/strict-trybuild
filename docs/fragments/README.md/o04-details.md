## Choose how to report results

| Call | Snapshot policy | Result |
|---|---|---|
| `run()` | Read `TRYBUILD` from the environment | Print the report and return an error for setup failure, a failed case, or a newly created review snapshot. |
| `try_run(update)` | Use the supplied `Update` | Return a `Report` without printing. A setup failure returns `Err`. Inspect each `CaseReport::outcome` even when the call succeeds. |

Register passing and failing cases together to run them in declaration order. A generated Cargo project inherits the workspace profiles, referenced dependencies, and patch tables. Local paths resolve from the generated manifest, while diagnostics refer to the original source files. If Cargo rejects a local dependency, check that its package name and version satisfy the inherited requirement.

<br>
