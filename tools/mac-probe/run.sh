cd "$(dirname "$0")"; clang -w -o /tmp/p p.c || exit 1
export SECRET=1
B='(version 1)(deny default)(allow process-exec* (literal "/private/tmp/p"))(allow file-read* (literal "/private/tmp/p")(subpath "/usr/lib")(subpath "/System"))(allow file-write-data (literal "/dev/null"))(allow file-read-metadata)(allow signal (target self))(allow system-socket (socket-domain AF_UNIX))'
H='(allow sysctl-read (sysctl-name-prefix "hw."))'
try(){ echo "=== $1"; sandbox-exec -p "$2" /tmp/p; echo "exit $?"; }
echo "=== free"; /tmp/p
try "as now" "$B$H(allow process-info* (target self))"
try "no process-info" "$B$H"
try "deny name" "$B$H(allow process-info* (target self))(deny sysctl-read (sysctl-name \"kern.procargs2\"))"
try "deny procinfo others" "$B$H(allow process-info* (target self))(deny process-info* (target others))"
try "deny __sysctl" "$B$H(allow process-info* (target self))(deny syscall-unix (syscall-number SYS___sysctl))"
try "deny __sysctl, no info" "$B$H(deny syscall-unix (syscall-number SYS___sysctl))"
try "no sysctl at all" "$B"
try "deny jit" "$B$H(deny dynamic-code-generation)"
strings /System/Library/Sandbox/Profiles/*.sb 2>/dev/null | grep -hoE "procargs[a-z0-9]*|syscall-unix|dynamic-code-generation|system-privilege" | sort | uniq -c
grep -rhn "procargs" /System/Library/Sandbox/Profiles | head
