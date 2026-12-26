cd "$(dirname "$0")"; clang -w -o /tmp/p p.c || exit 1
export SECRET=1
B='(version 1)(deny default)(allow signal (target self))(allow system-socket (socket-domain AF_UNIX))'
H='(allow sysctl-read (sysctl-name-prefix "hw."))'
try(){ echo "=== $1"; /tmp/p "$2"; echo "exit $?"; }
echo "=== free"; /tmp/p ""
J="(deny dynamic-code-generation)"
try "allow then deny" "$B$H$J(allow syscall-unix)(deny syscall-unix (syscall-number SYS_sysctl SYS_proc_info))"
W=$(ls /System/Library/Frameworks/WebKit.framework/Versions/A/Resources/com.apple.WebProcess.sb /System/Library/Sandbox/Profiles/com.apple.WebKit.WebContent.sb 2>/dev/null | head -1); ls -la $W
L=$(grep -hoE "^ +SYS_[a-zA-Z0-9_]+" $W | sort -u | tr -d ' ' | grep -vxE "SYS_sysctl|SYS_proc_info")
try "WebKit list" "$B$H$J(deny syscall-unix)$(for l in $L; do echo "(when (defined? '$l) (allow syscall-unix (syscall-number $l)))"; done)"
log show --last 1m --style compact --predicate 'eventMessage CONTAINS "deny("' | grep "p(" | sed 's/.*deny/deny/' | sort | uniq -c | head -40
echo $L
