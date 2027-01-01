"""serve.py OUT DATA PHOTOS : the made-up mail server in a process of its own, so that it takes no time from the one that looks."""
import sys, time
from pathlib import Path
HERE = Path(__file__).resolve().parent; sys.path.insert(0, str(HERE))
import made
made.OUT, made.DATA, made.PHOTOS = map(Path, sys.argv[1:4]); made.mailbox(); print("ready", flush=True)
while True: time.sleep(60)
