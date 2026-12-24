"""Follow-up: peak of memory committed for an instant, and overhead without start-up."""
import ctypes, sqlite3, subprocess, sys
EXE, PY, DB = sys.argv[1], sys.executable, r"C:\tb\b.db"
k32 = ctypes.WinDLL("kernel32")

def tb(code, *options):
    p = subprocess.Popen([EXE, "run", "--db", DB, *options, "--", PY, "-c", code], stderr=subprocess.PIPE, text=True)
    err = p.communicate()[1]
    t = [ctypes.c_uint64() for _ in range(4)]
    k32.GetProcessTimes(ctypes.c_void_p(int(p._handle)), *[ctypes.byref(x) for x in t])
    own = sqlite3.connect(DB).execute("SELECT own_cpu_us FROM run ORDER BY id DESC").fetchone()[0] / 1000
    return err, own, (t[2].value + t[3].value) / 1e4

alloc = """
import ctypes,time
k=ctypes.WinDLL('kernel32'); k.VirtualAlloc.restype=ctypes.c_void_p
time.sleep(.333); p=k.VirtualAlloc(None,ctypes.c_size_t(600<<20),0x3000,4); assert p
assert k.VirtualFree(ctypes.c_void_p(p),0,0x8000); time.sleep(.3)
"""
for _ in range(3):
    print("private, instant:", [l.strip() for l in tb(alloc)[0].splitlines() if "MiB" in l and "peak" in l])
shared = "import mmap,time; m=mmap.mmap(-1,600<<20); time.sleep(1)"
print("shared section held 1 s:", [l.strip() for l in tb(shared)[0].splitlines() if "MiB" in l and "peak" in l])
short = [tb("pass", "--rate", "100")[1:] for _ in range(10)]
long = [tb("import time; time.sleep(8)", "--rate", "100")[1:] for _ in range(4)]
mean = lambda rows, i: sum(r[i] for r in rows) / len(rows)
print(f"overhead per 8 s at 100 Hz: tool {mean(long,0)-mean(short,0):.1f} ms, Windows {mean(long,1)-mean(short,1):.1f} ms")
