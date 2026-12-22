# The 25 popular sites

The list is `tools/sites.tsv`; `tools/sites.py` runs it (see its header for
what "pass" means). Results depend on the live sites and on the network they
are loaded from, so rerun before relying on them.

## Run of 2026-12-22

Loaded from a cloud datacenter. Native engine: this list's first fixes, on
main at 6618931. Chromium engine: PR 57's branch, not yet on main.

| Site | Native | Chromium |
|---|---|---|
| google | blocked | pass (failed once in three runs) |
| bing | pass | pass |
| duckduckgo | blocked | blocked (passed once in three runs) |
| bbc | pass | pass |
| apnews | blocked | pass |
| npr | pass | blocked |
| cnn | pass | pass |
| youtube | blocked | blocked |
| vimeo | blocked | blocked |
| twitch | pass | pass |
| amazon | pass, slow (42 s) | pass |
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
| **Total pass** | **12** | **18** |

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
