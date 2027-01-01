# An account logs in through the CLI, in a config directory of its own

`cy account add <name>` logs in to Claude Code in your terminal, in a new directory, `accounts/<name>/claude` in the data dir, and the daemon only records the account with that directory: `account.add` takes the directory as `project.add` takes a path, and never runs `claude`. The login is `claude auth login` with `CLAUDE_CONFIG_DIR` set to the directory and without the `ANTHROPIC_*` and `CLAUDE*` variables, because an API key or a token there counts as a login that isn't in the directory. It counts only when `claude auth status --json` in the directory says `loggedIn`. `claude auth login` doesn't show Claude Code's first-run screens, the theme picker and the welcome screen, so the CLI sets `hasCompletedOnboarding: true` in the directory's `.claude.json`, which makes Claude Code skip them; the contract test's `first_run` checks that it still does. Cloneyard never uses `~/.claude`, since a config directory shared with your own sessions broke the OAuth token refresh in the contract test.

`cy account login <name>` gives an account a new login once the old one has run out. By then clones have written in the account's directory, so `claude auth login` runs in a new one in `work/` in the data dir, and only its `.credentials.json` takes the place of the account's, in one rename. The new login has to be of the same Claude account and organization as the old one, as `oauthAccount` in both `.claude.json` files names them, since a project's `allowed-accounts` relies on it. Running clones go on meanwhile: Claude Code 2.1.323 reads `.credentials.json` again at each turn, and a refresh of the old login around the rename, which failed in 11 tries and succeeded in one, never wrote over the new one.

## Considered options

- **The login in the daemon**: the daemon has no terminal, and the browser flow may ask you to paste a code into one; a PTY streamed to the CLI waits for `cy attach`.
- **Interactive `claude` after the login, to show the first-run screens**: after the theme you would land in a session you have to leave, past a trust dialog for the current directory that the account would keep.
- **Answering the first-run screens in a PTY, as the contract test does**: it breaks whenever Claude Code rewords a screen, and the theme would be the default anyway.
- **`~/.claude`, or another directory you already have**: one shared with your own sessions breaks the OAuth token refresh.
- **The daemon deriving the directory from the name**: the CLI and the daemon could see different data dirs, and a login without a browser through `claude setup-token` would need a method of its own.
- **The new login in the account's own directory**: Claude Code would run the hooks and settings that clones left there, outside the sandbox, and a cancelled login could cost the old one.
- **The old login's account from `claude auth status`**: it runs `claude` on that directory, and it names nobody once a turn has failed for the login, as Claude Code then blanks the tokens.
- **Any Claude account as the new login**: a name in `allowed-accounts` would then stand for another organization without a word.
- **Stopping the account's clones, or refusing while they run**: they take the new login without it.

## Consequences

- `hasCompletedOnboarding` isn't documented: when Claude Code drops it, `first_run` fails, and an interactive clone would stop at the theme picker.
- The theme stays at Claude Code's default until `/theme` changes it for the account.
- Clones can write the `.claude.json` that names the old login's account, so a clone can have a login refused, or let another one pass that you chose yourself in the browser.
- `/logout` in an interactive clone removes `oauthAccount`, and `cy account login` refuses without it, as nothing is left to compare with.
- A failed turn's reason names `cy account login` when Claude Code marks the turn `authentication_failed`, as the texts differ: a login that ran out doesn't say `Not logged in`. Only headless clones get it, as an interactive one shows the failure in its terminal alone.
- A directory left in `accounts/` is never reused: `cy account add` with its name fails until you remove it.
