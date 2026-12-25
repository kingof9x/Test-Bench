# TestIng-bench

A/B performance testing for Windows and Linux. It runs two versions of a program (or the same
program under two runtimes) several times in an interleaved order, records CPU, memory, disk, GPU
and frame timing for the whole process tree, and says whether the difference is real or just noise.

**Status:** being built in milestones, see the pull requests.

## Try it

```
testing-bench doctor
```

prints what the tool can see on this machine: OS, CPU, GPU, driver and a hardware fingerprint.
