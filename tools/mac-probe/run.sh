cd "$(dirname "$0")"; clang -w -o /tmp/p p.c || exit 1
export SECRET=1
B='(version 1)(deny default)(allow signal (target self))(allow system-socket (socket-domain AF_UNIX))'
H='(allow sysctl-read (sysctl-name-prefix "hw."))'
try(){ echo "=== $1"; /tmp/p "$2"; echo "exit $?"; }
echo "=== free"; /tmp/p ""
N='(deny syscall-unix)(allow syscall-unix (require-not (syscall-number'
try "not 202" "$B$H$N 202))))"
try "not 202 336" "$B$H(deny dynamic-code-generation)$N 202 336))))"
try "not 202 sysctl-mib" "$B$H(deny dynamic-code-generation)$N SYS_sysctl SYS_proc_info))))"
log show --last 1m --style compact --predicate 'eventMessage CONTAINS "deny("' | grep "p(" | sed 's/.*deny/deny/' | sort | uniq -c | head -40
grep -rhn -A12 "syscall-unix" /System/Library/Sandbox/Profiles/com.apple.WebKit.WebContent*.sb /System/Library/Frameworks/WebKit.framework/Versions/A/Resources/*.sb 2>/dev/null | head -60
sw_vers; uname -m
