# cs-block

Ad and tracker blocking for both engines.

| File | What |
|---|---|
| `src/filter.rs` | the request rules of Adblock Plus lists and hosts files, and how they match |
| `src/lists.rs` | the lists on disk, their download, and the file of sites left alone |
| `src/lib.rs` | the one blocker the engines ask, the per-site switch, the counts |

## What the user sees

- On by default. `:block` says how many requests were blocked on this site;
  `:block off` / `:block on` switches it for the site (kept in
  `~/.cellsurf/block/off-sites`; from a private tab or with `--temp-profile`,
  "off" lasts for the run). `:block update` downloads the lists anew.
  `:set block no` turns it off altogether.
- The lists are [EasyList and EasyPrivacy](https://easylist.to/) by the
  EasyList authors (GPL 3+ or CC BY-SA 3.0+). They are not part of the
  program: it downloads them to `~/.cellsurf/block/` at the first start and
  again when they are four days old. `block_lists = URL URL` in the config
  (or `CELLSURF_BLOCK_LISTS`) names others; empty downloads nothing.
- Your own rules go in `~/.cellsurf/block/my-rules.txt`.
- Headless dumps and `--private` windows use the lists on disk and download
  none: a private window writes nothing.

## Left out

- Hiding elements (`##` rules): a blocked ad can leave its space empty.
- Regular-expression rules, and options that rewrite or add instead of
  block.
- Chromium only: WebSockets and service workers' own requests are not
  asked about, and what is in Chromium's cache from before blocking was
  turned on is not asked for again until a reload.

## Tests

`cargo test -p cs-block`; `listed_requests_are_not_sent` in `cs-native`;
`ads_are_blocked_and_the_site_switch_is_kept` and, with
`CELLSURF_E2E_CEF=1`, `chromium_blocks_ads` in cellsurf's `tests/e2e.rs`.
The fuzz target is `filters`.
