"""Independent checks of `testing-bench run` on Windows, against known workloads."""
import ctypes, json, os, sqlite3, subprocess, sys, time
import zstandard

EXE, PY = sys.argv[1], sys.executable
DB = r"C:\tb\check.db"
k32 = ctypes.WinDLL("kernel32", use_last_error=True)


def newest():
    db = sqlite3.connect(DB)
    db.row_factory = sqlite3.Row
    row = db.execute("SELECT * FROM run ORDER BY id DESC LIMIT 1").fetchone()
    count = db.execute("SELECT count(*) FROM run").fetchone()[0]
    db.close()
    samples = json.loads(zstandard.ZstdDecompressor().decompressobj().decompress(row["samples"]))
    return dict(row), samples, count


def tb(*command, options=(), show=True):
    done = subprocess.run([EXE, "run", "--db", DB, *options, "--", *command],
                          capture_output=True, text=True, timeout=90)
    if show:
        print(done.stderr)
    row, samples, _ = newest()
    return done, row, samples


def title(text):
    print(f"\n===== {text}", flush=True)


def mib(value):
    return f"{value / 2**20:.0f} MiB"


def peak(samples, key):
    return max(s.get(key) or 0 for s in samples)


title("1. CPU of 40 short-lived children, compared with what they measured themselves")
child = "import time\nwhile time.process_time()<.1: pass\nprint(time.process_time())"
parent = f"""
import subprocess,sys,time
t=0
for _ in range(20):
    ps=[subprocess.Popen([sys.executable,'-c',{child!r}],stdout=subprocess.PIPE,text=True) for _ in range(2)]
    t+=sum(float(p.communicate()[0]) for p in ps)
print(t+time.process_time())
"""
done, row, samples = tb(PY, "-c", parent)
last = samples[-1]
print("children + parent say", done.stdout.strip(), "s; tool says", (last["cpu_user_us"] + last["cpu_system_us"]) / 1e6)

title("2. Actual sampling rate against the requested one")
for hz in (10, 50, 100):
    _, row, samples = tb(PY, "-c", "import time; time.sleep(4)", options=["--rate", str(hz)], show=False)
    times = [s["at_us"] / 1000 for s in samples]
    gaps = sorted(b - a for a, b in zip(times[1:-1], times[2:-1]))
    rate = len(samples) / (row["wall_us"] / 1e6)
    print(f"asked {hz} Hz, got {rate:.1f} Hz; gap median {gaps[len(gaps)//2]:.1f} ms, max {gaps[-1]:.1f} ms; "
          f"own CPU {100*row['own_cpu_us']/row['wall_us']:.2f}%")

title("3. Memory peak that lasts a few milliseconds (600 MiB, freed at once)")
for _ in range(5):
    code = "import time; time.sleep(.33); b=bytearray(b'x')*(600<<20); del b; time.sleep(.3)"
    _, row, samples = tb(PY, "-c", code, show=False)
    print("reported peak: private", mib(peak(samples, "private_bytes")), "working set", mib(peak(samples, "resident_bytes")))
held = "import time; b=bytearray(b'x')*(600<<20); time.sleep(1)"
_, row, samples = tb(PY, "-c", held, show=False)
print("held for 1 s:  private", mib(peak(samples, "private_bytes")), "working set", mib(peak(samples, "resident_bytes")), "exact committed peak", mib(row["os_peak_bytes"]))
code = "import mmap,time; time.sleep(.333); m=mmap.mmap(-1,600<<20); m.close(); time.sleep(.3)"
for _ in range(3):
    _, row, samples = tb(PY, "-c", code, show=False)
    print("committed for microseconds: private", mib(peak(samples, "private_bytes")), "exact committed peak", mib(row["os_peak_bytes"]))

title("4. Wall time of a trivial program, direct and measured (15 each, interleaved)")
direct, measured = [], []
for _ in range(15):
    start = time.perf_counter()
    subprocess.run(["cmd", "/c", "exit"])
    direct.append((time.perf_counter() - start) * 1000)
    measured.append(tb("cmd", "/c", "exit", show=False)[1]["wall_us"] / 1000)
print(f"median direct {sorted(direct)[7]:.1f} ms, reported by the tool {sorted(measured)[7]:.1f} ms "
      f"(range {min(measured):.1f} to {max(measured):.1f})")

title("4b. Own overhead against what Windows charged the tool (whole process, 15.6 ms steps)")
p = subprocess.Popen([EXE, "run", "--db", DB, "--rate", "100", "--", PY, "-c", "import time; time.sleep(8)"], stderr=subprocess.PIPE)
p.communicate()
times = [ctypes.c_uint64() for _ in range(4)]
k32.GetProcessTimes(ctypes.c_void_p(int(p._handle)), *[ctypes.byref(t) for t in times])
row, _, _ = newest()
print(f"tool says {row['own_cpu_us']/1000:.1f} ms, Windows says {(times[2].value+times[3].value)/1e4:.1f} ms including start-up")

title("4c. Opening a database made by the previous build")
old_db = r"C:\tb\old.db"
subprocess.run([sys.argv[2], "run", "--db", old_db, "--", "cmd", "/c", "exit"], capture_output=True, check=True)
again = subprocess.run([EXE, "run", "--db", old_db, "--", "cmd", "/c", "exit"], capture_output=True, text=True)
print("exit", again.returncode, again.stderr.strip().splitlines()[-1])

title("5. More than 256 processes")
many = "import subprocess\nps=[subprocess.Popen('ping -n 6 127.0.0.1',stdout=-3) for _ in range(300)]\n[p.wait() for p in ps]"
_, row, samples = tb(PY, "-c", many)
print("peak processes", peak(samples, "processes"))

title("6. A child that asks to break away from the job")
breakaway = """
import subprocess,sys
try:
    subprocess.Popen([sys.executable,'-c','import time; time.sleep(1)'],creationflags=0x01000000).wait(); print('child started')
except OSError as e: print('child FAILED to start:',e)
"""
print("direct:  ", subprocess.run([PY, "-c", breakaway], capture_output=True, text=True).stdout.strip())
done, row, samples = tb(PY, "-c", breakaway, show=False)
print("measured:", done.stdout.strip(), "| peak processes", peak(samples, "processes"))

title("7. Exit codes, missing program, batch file, spaces and quotes")
print("exit 7 ->", tb("cmd", "/c", "exit 7", show=False)[0].returncode)
print("crash 0xC0000005 ->", tb(PY, "-c", "import os; os._exit(-1073741819)", show=False)[0].returncode)
missing = subprocess.run([EXE, "run", "--db", DB, "--", "no-such-program"], capture_output=True, text=True)
print("missing program ->", missing.returncode, missing.stderr.strip())
os.makedirs(r"C:\tb\with space", exist_ok=True)
with open(r"C:\tb\with space\hello.bat", "w") as f:
    f.write("@echo off\necho got [%~1] [%~2]\n")
print("batch file ->", tb(r"C:\tb\with space\hello.bat", "a b", "c", show=False)[0].stdout.strip())
print("quotes ->", tb(PY, "-c", "import sys; print(sys.argv[1:])", 'a "b" c', "d\\", "", show=False)[0].stdout.strip())

title("8. Ctrl+C while the program runs, and while only a leftover child runs")
helper = """
import ctypes,sys,time
k=ctypes.WinDLL('kernel32'); k.FreeConsole(); print('attach',k.AttachConsole(int(sys.argv[1])))
k.SetConsoleCtrlHandler(None,1); print('send',k.GenerateConsoleCtrlEvent(0,0)); time.sleep(.3)
"""
cases = {
    "program running": "import time; time.sleep(20)",
    "leftover child": "import subprocess,sys; subprocess.Popen([sys.executable,'-c','import signal,time; signal.signal(signal.SIGINT,signal.SIG_IGN); time.sleep(20)'])",
}
for name, code in cases.items():
    _, _, before = newest()
    start = time.perf_counter()
    p = subprocess.Popen([EXE, "run", "--db", DB, "--", PY, "-c", code], creationflags=subprocess.CREATE_NEW_CONSOLE)
    time.sleep(2.5)
    sent = subprocess.run([PY, "-c", helper, str(p.pid)], capture_output=True, text=True)
    try:
        code = p.wait(8)
    except subprocess.TimeoutExpired:
        code = "STILL RUNNING"
        p.kill()
    row, _, after = newest()
    print(f"{name}: {sent.stdout.split()} tool exit {code} after {time.perf_counter()-start:.1f} s, "
          f"runs saved {after-before}, left running {row['left_running']}, exit code {row['exit_code']}")
