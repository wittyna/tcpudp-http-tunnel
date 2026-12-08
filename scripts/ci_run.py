"""Run a CI command and expose its failure details in the public job annotations."""
from collections import deque
import os
import re
import subprocess
import sys


def main():
    if len(sys.argv) < 2:
        raise SystemExit('Usage: ci_run.py command [arguments ...]')
    tail = deque(maxlen=160)
    with subprocess.Popen(sys.argv[1:], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, encoding='utf-8', errors='replace') as process:
        for line in process.stdout:
            print(line, end='', flush=True)
            tail.append(line)
        result = process.wait()
    if result and os.environ.get('GITHUB_ACTIONS') == 'true':
        message = re.sub(r'\x1b\[[0-9;]*m', '', ''.join(tail))[-16000:]
        # GitHub limits each annotation; put the final failure summary first.
        chunks = [message[start:start + 3000] for start in range(0, len(message), 3000)]
        for index, chunk in reversed(list(enumerate(chunks, start=1))):
            escaped = chunk.replace('%', '%25').replace('\r', '%0D').replace('\n', '%0A')
            print(f'::error title=Command failed ({index}/{len(chunks)})::{escaped}', flush=True)
    raise SystemExit(result)


if __name__ == '__main__':
    main()
