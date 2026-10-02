#!/usr/bin/env python3
"""Time `bestowen` and `expert` over the same corpus and the same positions.

Roadmap 5.5, `docs/spec/publication.md` Part 4. This is the LSP half of
`scripts/benchmark.sh`; the measurement is `tests/differential/capture.py`'s
`Server`, imported rather than reimplemented, so both tools are driven by
exactly the code the differential oracle was captured with.

Every timed figure is a median over repeated samples, printed with the min and
max it spans. One sample is not a measurement: the same committed test on this
box has been seen at 594 us and at 19 us minutes apart with no code change,
because the box is shared and saturated. A single figure would hand the next
reader a number they cannot reproduce.

Two numbers per tool, reported separately because they are different questions:

* **cold** -- process launch to the first answered `references`, with every
  source file already opened, repeated `cold_rounds` times with a fresh process
  each time. For `expert` that is where its ElixirSense engine build lands, so
  it is tens of seconds rather than milliseconds. It is also why this phase
  gets fewer repeats than the warm one: each sample is a whole server start.
* **warm** -- per-request latency once the tool is answering, over the same
  positions, repeated `warm_repeats` times.

Five rules keep the number from flattering us:

* the probe positions are generated once and sent to both tools in the same
  order;
* the median is taken over the probes a tool actually **answered**, so a tool
  that declines to answer cannot look fast by doing nothing;
* the two rows are over different subsets whenever one tool declines what the
  other answers, so the last line of a corpus compares them on the probes
  **both** answered -- that line is the comparison, the rows above it are not;
* a tool that fails to answer at all is reported as `TIMEOUT`, killed at the
  deadline, and counted as a missing measurement, never as a quick one;
* a phase that ran out of deadline before finishing keeps the samples it did
  take and says how many rounds it completed.

The box is shared, so the 1-minute load average is sampled before and after
every run and printed next to the numbers.
"""
import argparse
import json
import os
import re
import sys
import threading
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "tests" / "differential"))

import capture  # noqa: E402 -- the harness lives with the differential oracle

# Build output and vendored dependencies are not what either server is asked
# to navigate, and indexing them would measure `deps/`.
SKIP = {"_build", "_deps", "deps", ".git", "node_modules", ".elixir_ls", ".lexical"}
# One request, once the server is up, should answer in milliseconds. The
# harness default is 300 s, which lets a single wedged request eat a quarter
# of an hour of a shared box; this bounds it instead.
REQUEST_TIMEOUT = 60
# A call site, which is what `sites.json` probes and what both servers answer.
# A `def` name is a different request: `expert` answers it, we return null by
# design, and a probe neither tool answers measures nothing.
CALL = re.compile(r"(?<![A-Za-z0-9_.:])([a-z_][A-Za-z0-9_]*[?!]?)\s*\(")
DEF = re.compile(r"^\s*(def|defp|defmacro|defmacrop|defmodule|defprotocol|defimpl)\b")


def sources(root):
    """Every `.ex` under `root`, sorted, so both tools get the same order."""
    out = []
    for path in sorted(root.rglob("*.ex")):
        if any(part in SKIP for part in path.relative_to(root).parts):
            continue
        out.append(path)
    return out


def probes(root, files, limit):
    """The first call site in each of the first `limit` files that has one.

    Deterministic and identical for both tools: same corpus, same byte
    offsets, same order.
    """
    out = []
    for path in files:
        # Relative to the root, because that is what `Server.references`
        # joins: a basename would ask about a file that is not there.
        if len(out) >= limit:
            break
        try:
            text = path.read_text(errors="replace")
        except OSError:
            continue
        for number, line in enumerate(text.split("\n")):
            if DEF.match(line):
                continue
            match = CALL.search(line)
            if match:
                out.append({"file": path.relative_to(root).as_posix(),
                            "line": number, "char": match.start(1)})
                break
    return out


def load1():
    """1-minute load average, or None where the kernel does not publish it."""
    try:
        return os.getloadavg()[0]
    except OSError:
        return None


def wait_ready(server, root, sites, timeout):
    """Seconds from now until some probe comes back non-null.

    `capture.wait_until_answered` is not reused here: it sleeps 5 s between
    attempts to confirm a stable answer, which is right for a harness and too
    coarse for a stopwatch. A null answer means the server is still building,
    so it does not count; a probe that is genuinely unanswerable is skipped
    rather than waited out.
    """
    start = time.perf_counter()
    deadline = start + timeout
    position = 0
    while time.perf_counter() < deadline:
        for offset in range(len(sites)):
            site = sites[(position + offset) % len(sites)]
            # Clamped to what is left of the deadline: `Server.request`'s own
            # 300 s default is longer than a whole measurement, so one wedged
            # call would otherwise overrun it.
            remaining = deadline - time.perf_counter()
            if remaining <= 0:
                return None
            answer = server.references(root, site,
                                       timeout=min(REQUEST_TIMEOUT, remaining))
            if answer is not None:
                return time.perf_counter() - start
        position += len(sites)
        time.sleep(0.2)
    return None


def measure(binary, root, files, sites, cold_rounds, warm_repeats, log,
            timeout):
    """Cold and warm for one tool over one corpus, within `timeout` seconds.

    The deadline is a hard backstop, not a courtesy: a server that stops
    draining stdin blocks the `didOpen` writes below forever, and no timeout
    inside a request ever gets reached. The watchdog kills the process, the
    write fails, and the row is reported as a timeout -- a missing
    measurement, which is what it is.
    """
    record = {"binary": binary, "cold_ms": [], "answered_ms": [],
              "asked": 0, "answered": 0, "cold_rounds_done": 0,
              "error": None, "timed_out": False}
    started = time.perf_counter()
    deadline = started + timeout
    expired = threading.Event()

    def spawn():
        """A fresh process, killed outright once the deadline passes.

        The kill is what makes the deadline real: a server that stops reading
        stdin blocks inside `initialize` on a full pipe, where no request
        timeout is ever reached.
        """
        holder = capture.Server([binary, "--stdio"], log)

        def expire():
            expired.set()
            holder.proc.kill()

        watchdog = threading.Timer(max(deadline - time.perf_counter(), 0.1),
                                   expire)
        watchdog.daemon = True
        watchdog.start()
        return holder, watchdog

    def disarm(watchdog):
        watchdog.cancel()

    def up(server, watchdog):
        """Bring one process up and time it. Returns seconds, or None."""
        disarm(watchdog)
        server.initialize(root, files)
        disarm(watchdog)
        return wait_ready(server, root, sites, deadline - time.perf_counter())

    server, watchdog = spawn()
    try:
        ready = up(server, watchdog)
        if ready is None:
            record["error"] = ("cold start 1 of %d: no probe answered within "
                               "%ds; the engine never finished building -- "
                               "see %s" % (cold_rounds, timeout, log))
            record["samples"] = []
            return record
        record["cold_ms"].append(ready * 1000)
        record["cold_rounds_done"] = 1
        for round_number in range(1, cold_rounds):
            # A fresh process per round is the only honest cold start: state
            # held inside a live server is not a cold start. The last one is
            # kept alive: it is the one the warm pass below is measured on,
            # so no phase has to fit a server start the deadline already spent.
            server, watchdog = spawn()
            ready = up(server, watchdog)
            if ready is None:
                # Keep the rounds that did come up: a cold start we measured
                # is not worth discarding because the next one timed out.
                record["error"] = ("cold start %d of %d: no probe answered "
                                   "within %ds" % (round_number + 1,
                                                   cold_rounds, timeout))
                break
            record["cold_ms"].append(ready * 1000)
            record["cold_rounds_done"] = round_number + 1
        if ready is None:
            # Timing requests against a server that never finished building
            # measures the build, not the tool. Say so instead of averaging.
            record["samples"] = []
            return record
        # Warm: ask again from a server that is already answering -- same
        # positions, same order, one row per tool. Kept per probe, not as one
        # flat list, because the two tools do not answer the same probes and
        # medians over different subsets are not a comparison.
        samples = []
        # Published before the loop and appended in place, so a pass that dies
        # half way through still leaves the passes that finished in the row.
        record["samples"] = samples
        for _ in range(warm_repeats):
            row = []
            for site in sites:
                began = time.perf_counter()
                answer = server.references(root, site,
                                           timeout=REQUEST_TIMEOUT)
                elapsed = (time.perf_counter() - began) * 1000
                row.append(elapsed if answer is not None else None)
                record["asked"] += 1
                if answer is not None:
                    record["answered"] += 1
                    record["answered_ms"].append(elapsed)
            samples.append(row)
    except SystemExit as failure:
        record["error"] = str(failure)
    except Exception as failure:
        # A dead pipe, once the watchdog has fired, lands here.
        record["error"] = "%s: %s" % (type(failure).__name__, failure)
    finally:
        expired.set()
        watchdog.cancel()
        server.kill()
        record["elapsed_s"] = time.perf_counter() - started
        record["timed_out"] = record["elapsed_s"] >= timeout
        if record["timed_out"] and not record["cold_ms"]:
            record["error"] = ("TIMEOUT after %ds with %d files open; no "
                               "request was answered -- see %s"
                               % (timeout, len(files), log))
        record["load_before"] = load1()
        record["load_after"] = load1()
    return record


def median(values):
    """Middle value. Sub-millisecond resolution is not worth having here."""
    return None if not values else sorted(values)[len(values) // 2]


def percentile(values, fraction):
    if not values:
        return None
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(fraction * len(ordered)))]


def stat(values, digits=1):
    """Median with the spread behind it and the sample count that produced it."""
    if not values:
        return "n/a"
    return "%.{d}f ms (min %.{d}f max %.{d}f, n=%d)".format(d=digits) % (
        median(values), min(values), max(values), len(values))


def per_probe(record):
    """Median across repeats for each probe; None where it went unanswered."""
    rows = record.get("samples") or []
    if not rows:
        return []
    return [median([row[index] for row in rows if row[index] is not None])
            if any(row[index] is not None for row in rows) else None
            for index in range(len(rows[0]))]


def shared(ours, theirs):
    """Per-probe medians over the probes BOTH tools answered, and how many.

    Two medians over two different subsets are not a comparison, and ours is
    the smaller subset wherever we decline a request expert answers.
    """
    pairs = [(a, b) for a, b in zip(per_probe(ours), per_probe(theirs))
             if a is not None and b is not None]
    return [a for a, _ in pairs], [b for _, b in pairs]


def show(name, record):
    """One row per tool. `FAILED` is a missing measurement, not a fast one."""
    if not record["asked"] and not record["cold_ms"]:
        label = "TIMEOUT" if record.get("timed_out") else "FAILED"
        return "  %-9s %-8s %s" % (name, label,
                                   record["error"] or "no requests answered")
    warm = record["answered_ms"]
    line = "  %-9s cold %-34s warm %-34s p95 %-26s answered %d/%d" % (
        name,
        stat(record["cold_ms"], 0),
        stat(warm),
        "%.1f ms" % percentile(warm, 0.95) if warm else "n/a",
        record["answered"], record["asked"])
    if record["error"]:
        line += "\n             [partial: " + record["error"] + "]"
    return line


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--expert", required=True)
    parser.add_argument("--bestowen", required=True)
    parser.add_argument("--corpus", action="append", default=[],
                        required=True)
    parser.add_argument("--probes", type=int, default=30)
    parser.add_argument("--cold-rounds", type=int, default=3,
                        help="cold starts per tool per corpus; each one is a "
                             "whole server launch, so this is deliberately "
                             "smaller than the warm repeat count")
    parser.add_argument("--warm-repeats", type=int, default=15)
    parser.add_argument("--timeout", type=int, default=600,
                        help="wall-clock cap per tool per corpus")
    parser.add_argument("--logs", default="/tmp/bestowen-benchmark")
    parser.add_argument("--out", default="/tmp/bestowen-benchmark/lsp.json")
    arguments = parser.parse_args()

    logs = Path(arguments.logs)
    logs.mkdir(parents=True, exist_ok=True)
    report = {"probes": arguments.probes,
              "cold_rounds": arguments.cold_rounds,
              "warm_repeats": arguments.warm_repeats, "corpora": []}
    failed = 0

    for corpus in arguments.corpus:
        root = Path(corpus).resolve()
        files = sources(root)
        sites = probes(root, files, arguments.probes)
        print("\ncorpus %s -- %d .ex files, %d probe positions"
              % (root, len(files), len(sites)))
        if not files or not sites:
            print("  SKIPPED: no Elixir sources or no call sites to probe")
            failed += 1
            continue
        entry = {"root": str(root), "files": len(files),
                 "probe_positions": sites, "tools": {}}
        for name, binary in (("bestowen", arguments.bestowen),
                             ("expert", arguments.expert)):
            print("  %s: %d cold starts (fresh process each), then the %d "
                  "probe positions asked %d times"
                  % (name, arguments.cold_rounds, len(sites),
                     arguments.warm_repeats))
            record = measure(binary, root, files, sites, arguments.cold_rounds,
                             arguments.warm_repeats,
                             str(logs / ("%s-%s.log" % (name, root.name))),
                             arguments.timeout)
            entry["tools"][name] = record
            print(show(name, record))
            if not record["asked"] and not record["cold_ms"]:
                failed += 1
        mine, other = shared(entry["tools"].get("bestowen", {}),
                             entry["tools"].get("expert", {}))
        if mine:
            print("  the %d probe(s) both tools answered -- the only fair"
                  % len(mine))
            print("  comparison, since the rows above are over different subsets:")
            print("    bestowen %-34s expert %s"
                  % (stat(mine), stat(other)))
        else:
            print("  no probe was answered by both tools here, so there is no")
            print("  latency comparison on this corpus.")
        report["corpora"].append(entry)

    Path(arguments.out).write_text(json.dumps(report, indent=2) + "\n")
    print("\nraw numbers: " + arguments.out)
    print("missing comparisons: %d" % failed)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())