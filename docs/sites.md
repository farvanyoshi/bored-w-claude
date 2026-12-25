# The 25 popular sites

The list is `tools/sites.tsv`; `tools/sites.py` runs it (see its header for
what "pass" means). Results depend on the live sites and on the network they
are loaded from, so rerun before relying on them.

## Run of 2026-12-24 (main 78d19ce and the fixes below)

The native column is a run at 78d19ce with the fixes below; the Chromium
column is from a run earlier the same day, at ba0c636.

Loaded from a cloud datacenter with 4 cores. "Looks wrong" means the page
passes the check but a comparison of its screenshot with Chromium's shows a
fault.

| Site | Native | Chromium |
|---|---|---|
| google | **bot check** | pass |
| bing | pass; the menu icon at the top right is a white box | pass |
| duckduckgo | **bot check** | pass |
| bbc | pass | pass |
| apnews | pass, looks wrong | **bot check** |
| npr | pass | **bot check** |
| cnn | pass; the header links can be missing on a busy machine | pass |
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
| bluesky | pass (posts show); the small pictures beside posts are blank | pass |
| mastodon | pass | pass |
| **Total pass** | **17** | **18** |

## Exceptions

- **Bot check:** the site answers with a challenge or an "access denied" page.
  cellsurf sends an honest User-Agent and does not work around these. Some may
  let a home connection through; that has not been tested. Which sites do this
  varies between runs: apnews refused the native engine in earlier runs, and
  refused Chromium in this one. A script error on Google's check page is fixed
  natively; whether a person can now complete that check has not been tested.
  Cloudflare's check still errors inside its own script natively, so use
  `--engine cef` there. Cloudflare says custom browser engines may have trouble.
- **github** could not be reached from the test machine (its network refuses
  other repositories' pages), so there is no result either way.
- Video sites are checked for their page only, **not for playback**.
- Sign-in is not tested.

## Load times, native

Seconds until the page stops changing and the screenshot is taken.

| Site | Time | Note |
|---|---|---|
| bing | 7 to 14 | |
| cnn | 14 | |
| bbc, apnews | 30 | some are quiet long before; the screenshot waits out its limit |
| bluesky | 10 to 12 | about 1 run in 3 can lose the posts to the 3 s script limit |
| amazon | 27 to 30 | style computation |
| npr | 30 | the screenshot's time limit: the page changes twice a second for ever |

## What we can fix (native engine)

| Site | Problem |
|---|---|
| apnews | the logo covers the first label of the header's second row |
| cnn | building the header takes close to the 3 s script limit (style computation) |
| bing | the menu icon at the top right is drawn as a white box |
| reddit, mdn | parts built on Shadow DOM are missing or unstyled |
| bluesky | the small pictures beside posts are blank |
| amazon, npr, bbc, apnews | load time |

Fixed on 2026-12-24: apnews crashed the script engine ("RefCell already
borrowed"); icons drawn with CSS image masks (crates, mdn, wikipedia) were
blank; words were split inside `white-space: nowrap` (apnews); CNN's script was
stopped before its header links showed (repeated work in `classList` and in
restyling, and `inert` could not be assigned); Bluesky's avatar was under its
banner (positioned boxes in flex and grid were painted first); Bing showed
links meant for screen readers (the old `clip` property) and had no logo
(pictures in `content: url()`); Google's reCAPTCHA script failed because a new
same-origin frame had no built-ins. The amazon sidebar is on the left since the
right-to-left work.

Chromium refuses to run as root; run `tools/sites.py --engine cef` as an
ordinary user.
