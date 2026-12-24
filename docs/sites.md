# The 25 popular sites

The list is `tools/sites.tsv`; `tools/sites.py` runs it (see its header for
what "pass" means). Results depend on the live sites and on the network they
are loaded from, so rerun before relying on them.

## Run of 2026-12-24 (main ba0c636 and the fixes below)

Loaded from a cloud datacenter with 4 cores. "Looks wrong" means the page
passes the check but a comparison of its screenshot with Chromium's shows a
fault.

| Site | Native | Chromium |
|---|---|---|
| google | **bot check** | pass |
| bing | pass; the logo and Rewards badge are missing | pass |
| duckduckgo | **bot check** | pass |
| bbc | pass | pass |
| apnews | pass, looks wrong | **bot check** |
| npr | pass | **bot check** |
| cnn | pass, looks wrong | pass |
| youtube | **bot check** | **bot check** |
| vimeo | **bot check** | **bot check** |
| twitch | pass | pass |
| amazon | pass, looks wrong | pass |
| ebay | **bot check** | **bot check** |
| etsy | **bot check** | **bot check** |
| wikipedia | pass | pass |
| mdn | pass; search, filter and theme controls are missing | pass |
| python | pass | pass |
| rust-book | pass | pass |
| github | not run | not run |
| stackoverflow | **bot check** | pass |
| crates | pass | pass |
| hackernews | pass | pass |
| lobsters | pass | pass |
| reddit | pass, looks wrong | pass |
| bluesky | pass (posts show) | pass |
| mastodon | pass | pass |
| **Total pass** | **17** | **18** |

## Exceptions

- **Bot check:** the site answers with a challenge or an "access denied" page.
  cellsurf sends an honest User-Agent and does not work around these. Some may
  let a home connection through; that has not been tested. Which sites do this
  varies between runs: apnews refused the native engine in earlier runs, and
  refused Chromium in this one.
- **github** could not be reached from the test machine (its network refuses
  other repositories' pages), so there is no result either way.
- Video sites are checked for their page only, **not for playback**.
- Sign-in is not tested.

## Load times, native

Seconds until the page stops changing and the screenshot is taken.

| Site | Time | Note |
|---|---|---|
| bing | 7 to 14 | |
| bluesky | 10 to 12 | about 1 run in 3 can lose the posts to the 3 s script limit |
| amazon | 27 to 30 | style computation |
| npr | 30 | the screenshot's time limit: the page changes twice a second for ever |

## What we can fix (native engine)

| Site | Problem |
|---|---|
| amazon | the filter column is drawn on the right, over the product cards |
| apnews | the logo covers the first label of the header's second row |
| cnn | the header's section links and buttons are missing |
| reddit, mdn | parts built on Shadow DOM are missing or unstyled |
| bluesky | the avatar is cut off by the banner |
| amazon, npr | load time |

Fixed by this run: apnews crashed the script engine ("RefCell already
borrowed"), icons drawn with CSS image masks (crates, mdn, wikipedia) were
blank, and words were split inside `white-space: nowrap` (apnews). The amazon
sidebar is fixed by the right-to-left work (PR 98, not in this run).

Chromium refuses to run as root; run `tools/sites.py --engine cef` as an
ordinary user.
