# Regression corpus

`<target>/<name>.in` holds the minimised input of every fixed finding,
named after what it caught. `cs-fuzz replay` (and the `corpus_replays`
test) runs each file through its target; it must come out Ok.

`known.tsv` lists inputs that still fail, one per line, tab-separated:

```
target/file.in	signature	reason
```

The signature is the one `cs-fuzz try` or the report prints. A listed
file must keep failing with it; when it passes, remove the line.
Lines starting with `#` and blank lines are ignored.
