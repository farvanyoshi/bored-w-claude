cd "$(dirname "$0")"; clang -w -o /tmp/p p.c || exit 1
export SECRET=1
B='(version 1)(deny default)(allow signal (target self))(allow system-socket (socket-domain AF_UNIX))'
H='(allow sysctl-read (sysctl-name-prefix "hw."))'
try(){ echo "=== $1"; /tmp/p "$2"; echo "exit $?"; }
echo "=== free"; /tmp/p ""
try "as now" "$B$H(allow process-info* (target self))"
try "no process-info" "$B$H"
try "deny name" "$B$H(allow process-info* (target self))(deny sysctl-read (sysctl-name \"kern.procargs2\"))"
try "deny procinfo others" "$B$H(allow process-info* (target self))(deny process-info* (target others))"
try "deny __sysctl" "$B$H(allow process-info* (target self))(deny syscall-unix (syscall-number 202))"
try "deny __sysctl, no info" "$B$H(deny syscall-unix (syscall-number 202))"
try "no sysctl at all" "$B"
try "deny jit" "$B$H(deny dynamic-code-generation)"
try "deny sysctl" "$B(deny sysctl*)(allow process-info* (target self))"
try "all calls but few" "$B$H(deny syscall-unix)(allow syscall-unix (syscall-number 1 3 4 5 6 20 73 74 97 197 220 274 327 398 399))"
grep -rhoE "\(syscall-number [^)]*sysctl[^)]*\)|SYS_[a-z_]*sysctl[a-z_]*" /System/Library/Sandbox/Profiles | sort | uniq -c | head
log show --last 1m --style compact --predicate 'eventMessage CONTAINS "deny("' | grep "p(" | sed 's/.*deny/deny/' | sort | uniq -c | head -40
