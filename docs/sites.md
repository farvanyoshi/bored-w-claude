# The 25 popular sites

The list is `tools/sites.tsv`; `tools/sites.py` runs it (see its header for
what "pass" means). Results depend on the live sites and on the network they
are loaded from, so rerun before relying on them.

## Run of 2026-12-27 (main 52373f7)

Both columns are from one run, three pages at a time, from a cloud datacenter
with 4 cores. The native sites were run again after the last script engine
changes (142b4bb), with nothing newly broken. "Looks wrong" means the page passes the check but the screenshot
shows a fault.

| Site | Native | Chromium |
|---|---|---|
| google | **bot check** | **bot check** |
| bing | pass | pass |
| duckduckgo | **bot check** | **bot check** |
| bbc | pass | pass |
| apnews | pass, looks wrong | pass |
| npr | pass | pass |
| cnn | pass | pass |
| youtube | **bot check** | **bot check** |
| vimeo | **bot check** | **bot check** |
| twitch | pass | pass |
| amazon | pass | pass |
| ebay | **bot check** | **bot check** |
| etsy | **bot check** | **bot check** |
| wikipedia | pass | pass |
| mdn | pass | pass |
| python | pass | pass |
| rust-book | pass | pass |
| github | not run | not run |
| stackoverflow | **bot check** | pass |
| crates | pass | pass |
| hackernews | pass | pass |
| lobsters | pass | pass |
| reddit | pass | pass |
| bluesky | pass; the small pictures beside posts are blank | pass |
| mastodon | pass | pass |
| **Total pass** | **17** | **18** |

## Exceptions

- **Bot check:** the site answers with a challenge or an "access denied" page.
  cellsurf sends an honest User-Agent and does not work around these. Some may
  let a home connection through; that has not been tested. Which sites do this
  varies between runs: npr, apnews and Google's Chromium column have changed
  from one run to the next. YouTube puts "Sign in to confirm you're not a bot"
  where the video goes. `tools/sites.py` counts that as a pass, because the
  rest of the page has enough text; it is counted as a bot check here. In the
  run above only the header of that page was drawn natively; that is fixed
  (checked on a channel page, as the video page then showed this machine
  Google's check instead). A script error on Google's check page
  is fixed natively; whether a person can now complete that check has not been
  tested. Cloudflare's check still errors inside its own script natively, so
  use `--engine cef` there. Cloudflare says custom browser engines may have
  trouble.
- **github** could not be reached from the test machine (its network refuses
  other repositories' pages), so there is no result either way.
- Video sites are checked for their page only, **not for playback**.
- Sign-in is not tested.

## Load times, native

Seconds until the screenshot is taken, with three pages loading at once and
3 s of quiet waited for.

| Site | Time | Note |
|---|---|---|
| bbc, apnews | 30 | the screenshot's time limit |
| twitch, cnn | 20 to 21 | |
| npr | 19 | |
| reddit, duckduckgo, bing | 16 to 18 | |
| amazon, bluesky | 15 | |

## What we can fix (native engine)

| Site | Problem |
|---|---|
| apnews | the logo covers the first label of the header's second row |
| bluesky | the small pictures beside posts are blank |
| cnn, bbc, apnews, twitch | load time |

Fixed since the run of 2026-12-24: MDN's search, filter and theme controls and
Reddit's Shadow DOM parts show, and Bing and Amazon look right.

Chromium refuses to run as root; run `tools/sites.py --engine cef` as an
ordinary user.
