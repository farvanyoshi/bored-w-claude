# The 25 popular sites

The list is `tools/sites.tsv`; `tools/sites.py` runs it (see its header for
what "pass" means). Results depend on the live sites and on the network they
are loaded from, so rerun before relying on them.

## Run of 2026-12-22

Loaded from a cloud datacenter. Chromium on main 7baed74; native rerun after
IndexedDB was added.

| Site | Native | Chromium |
|---|---|---|
| google | bot check | pass |
| bing | pass, slow (33 s) | pass |
| duckduckgo | bot check | pass |
| bbc | pass | pass |
| apnews | bot check | bot check (passed in earlier runs) |
| npr | pass, slow (30 s) | bot check |
| cnn | pass | pass |
| youtube | bot check | bot check |
| vimeo | bot check | bot check |
| twitch | pass, thumbnails blank | pass |
| amazon | pass, slow (47 s) | pass |
| ebay | bot check | bot check |
| etsy | bot check | bot check |
| wikipedia | pass | pass |
| mdn | pass | pass |
| python | pass | pass |
| rust-book | pass | pass |
| github | not run | not run |
| stackoverflow | bot check | pass |
| crates | pass | pass |
| hackernews | pass, titles centred | pass |
| lobsters | pass | pass |
| reddit | pass, header overlaps | pass |
| bluesky | **fail** | pass |
| mastodon | pass | pass |
| **Total pass** | **15** | **18** |

## Exceptions

- **Bot check:** the site answers with a challenge or an "access denied" page.
  cellsurf sends an honest User-Agent and does not work around these. Some may
  let a home connection through; that has not been tested. Which sites do this
  varies between runs, the default search (duckduckgo) included.
- **github** could not be reached from the test machine, so there is no result
  either way.
- Video sites are checked for their page only, **not for playback**.
- Sign-in is not tested.

## What we can fix (native engine)

| Site | Problem |
|---|---|
| bluesky | the profile header loads but the posts stay as placeholders: scripts exceed the 3 s budget |
| hackernews | quirks mode: tables should not inherit `<center>`'s text alignment, and the table itself should be centred |
| amazon, npr, bing | load time, mostly style computation |
| twitch | category thumbnails stay blank |
| reddit | header labels overlap |
| bbc | the lead image covers part of the "NEWS" heading |

Chromium refuses to run as root; run `tools/sites.py --engine cef` as an
ordinary user.
