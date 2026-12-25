"""Run a command with a terminal and type one line: on-tty.py LINE COMMAND...

With LINE as -, the command has no terminal at all. For test-install.sh.
"""
import os
import pty
import subprocess
import sys

line, command = sys.argv[1], sys.argv[2:]
if line == "-":
    sys.exit(subprocess.run(command, start_new_session=True).returncode)

pid, terminal = pty.fork()
if pid == 0:
    os.execvp(command[0], command)
output = b""
typed = False
while True:
    try:
        chunk = os.read(terminal, 4096)
    except OSError:  # Linux, once the command has exited
        break
    if not chunk:
        break
    output += chunk
    if not typed and b"[y/N]" in output:
        os.write(terminal, line.encode() + b"\n")
        typed = True
sys.stdout.buffer.write(output)
sys.exit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))
