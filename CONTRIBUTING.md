# Contributing

Bug reports and pull requests are welcome. For a large change, open an issue
first, so we can agree on it before you spend time.

## Make a change

1. Create a branch from `main`. Nobody pushes to `main` directly.
2. Make the change, with a test for it.
3. Run the checks:
   ```
   cargo fmt
   cargo clippy --all-targets
   cargo test
   ```
4. Open a pull request. GitHub tests it on Windows, and you can download the program
   that it built from the **CI** run to try it.
5. When the checks pass, it is squashed into one commit on `main` and released.

If you change how `.htaccess` or PHP works, also run
`tests/compare_with_apache.py` on Linux. It needs Apache with PHP.

## Releases

Every merge to `main` publishes a release by itself. Nobody edits a version number.
The title of the pull request decides the next version and shows in the release notes:

| Title | Example | Version |
| --- | --- | --- |
| Starts with `feat:` | `feat: share a folder as a ZIP` | 1.2.3 to 1.3.0 |
| Has `!` before the colon | `feat!: drop Windows 10` | 1.2.3 to 2.0.0 |
| Anything else | `Fix the port check` | 1.2.3 to 1.2.4 |

So write the title for the people who use RightHost.
