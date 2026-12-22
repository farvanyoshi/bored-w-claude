# The 25 popular sites

The list is `tools/sites.tsv`; `tools/sites.py` runs it (see its header for
what "pass" means). Results depend on the live sites and on the network they
are loaded from, so rerun before relying on them.

## Run of 2026-12-22

Loaded from a cloud datacenter, both engines on main at ff8c8cf plus this
list's first fixes.

| Site | Native | Chromium |
|---|---|---|
| google | blocked | pass |
| bing | pass | pass |
| duckduckgo | **fail** (connection reset) | **fail** (request failed) |
| bbc | pass | pass |
| apnews | blocked | blocked (passed in two earlier runs) |
| npr | pass | blocked |
| cnn | pass | pass |
| youtube | blocked | blocked |
| vimeo | blocked | blocked |
| twitch | pass | pass |
| amazon | pass, slow (51 s) | pass |
| ebay | blocked | blocked |
| etsy | blocked | blocked |
| wikipedia | pass | pass |
| mdn | pass | pass |
| python | pass | pass |
| rust-book | **fail** | pass |
| github | not run | not run |
| stackoverflow | blocked | pass |
| crates | **fail** | pass |
| hackernews | pass | pass |
| lobsters | pass | pass |
| reddit | pass | pass |
| bluesky | **fail** | pass |
| mastodon | **fail** | pass |
| **Total pass** | **12** | **17** |

The search engines and news sites with bot checks vary from run to run.
duckduckgo, the default search, has answered with a bot check, a dropped
connection and (Chromium only) a results page.

## Exceptions

- **Blocked** sites answer with a bot check or an "access denied" page.
  cellsurf sends an honest User-Agent and does not work around these. Some
  may let a home connection through; that has not been tested.
- **github** could not be reached from the test machine, so there is no
  result either way.
- Video sites are checked for their page only, **not for playback**.
- Sign-in is not tested.

## Native failures

| Site | Cause | Fix |
|---|---|---|
| rust-book | the sidebar needs custom elements | PR 54 |
| crates, mastodon | no `Intl` | PR 59 |
| bluesky | no `indexedDB`; its timers also exceed the 3 s script budget | open |

With PRs 54, 56, 58 and 59 merged in a scratch tree, rust-book, crates and
mastodon pass.
