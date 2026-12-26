cd "$(dirname "$0")"; clang -w -o /tmp/p p.c || exit 1
cp /tmp/p /tmp/other; export SECRET=1
/tmp/other wait & S=$!; sleep 1
B='(version 1)(deny default)(allow signal (target self))(allow system-socket (socket-domain AF_UNIX))(allow sysctl-read (sysctl-name-prefix "hw."))'
try(){ echo "=== $1"; /tmp/p "$2" $S; }
try free ""
try base "$B"
try "base, info self" "$B(allow process-info* (target self))"
try "deny info" "$B(deny process-info*)"
try "deny info others" "$B(deny process-info* (target others))"
try "deny procargs regex" "$B(deny sysctl-read (sysctl-name-regex #\"^kern.procargs2\"))"
try "deny by name" "$B(deny sysctl-read (sysctl-name-prefix \"kern.procargs\"))"
sleep 2; log show --last 1m --style compact --predicate 'eventMessage CONTAINS "deny("' | grep "p(" | sed 's/.*deny/deny/' | sort | uniq -c | head -30
grep -rhn "procargs" /System/Library/Sandbox/Profiles /System/Library/Frameworks/WebKit.framework/Versions/A/Resources/*.sb | sort | uniq -c | head -20
kill $S
