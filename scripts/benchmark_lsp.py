#!/usr/bin/env python3
"""Time LSP servers over one corpus at identical probe positions.

Every tool named with a repeatable `--tool NAME=COMMAND` is driven through
`tests/differential/capture.Server`: initialize, didOpen for every
`.ex` source file and for every probe file, then
`textDocument/references` at the same positions in the same
order for every tool: positions loaded from a repeatable
`--sites NAME=PATH` file per corpus when one is named for that corpus
basename, otherwise the first call site in each of the first `--probes`
files that has one. COMMAND is split with `shlex.split`, so a tool that
needs arguments or environment assignments is named in full, for
example `--tool elixir-ls='env ELS_MODE=language_server elixir launch.exs'`.

Cold is process launch (spawn, initialize and didOpen included) to the
first non-empty references answer, repeated with a fresh process per
round. Warm is per-request latency over the same
positions. Results are medians with min, max and sample counts; the box is
shared, so a single sample is never presented as a measurement.

Answered means a non-empty result list. An empty list or a null result is
counted beside the answered count and never enters a latency figure: a
server still indexing must not look fast by answering nothing. A tool
that never returns a non-empty answer is reported TIMEOUT or FAILED, a
missing measurement. The
shared comparison uses only probe positions every measured tool answered
non-empty, because medians over different subsets are not a comparison.
A phase that runs out of its deadline keeps the samples it completed.
The 1-minute load average is sampled before and after each tool.
Wins are published only from paired comparisons: for bestowen against each
other tool, the median paired difference over the shared probes with a
bootstrap confidence interval (--bootstrap resamples at --confidence,
default 95%). A win requires the interval to exclude zero and the median
difference to clear --min-effect-ms (default 0.5 ms); a loss is the mirror
image, and everything else is not_distinguishable. Cold starts are
reported per tool with their own interval, kept separate from warm, and
never carry a verdict: cold rounds are not probe-paired. The bootstrap
seed is fixed, so the same samples always give the same interval.

Transport ids are integers offset by 1000000: elixir-ls terminates on the
string ids `capture.Server` sends, and the offset keeps our ids clear of
the id space expert uses for its own server-to-client requests. This
server also polls for responses every 0.001 s instead of capture's
0.02 s default, which lowers the polling floor to about 1 ms rather
than removing it: a measured warm latency is the true latency rounded
up to the next poll tick, so sub-2 ms medians are floor-adjacent. The
differential harness keeps the 0.02 s default unchanged.
"""
import argparse
import json
import os
import re
import shlex
import random
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "tests" / "differential"))

import capture

SKIP = {"_build", "_deps", "deps", ".git", "node_modules", ".elixir_ls", ".lexical"}
REQUEST_TIMEOUT = 60
CALL = re.compile(r"(?:^|[^A-Za-z0-9_.:])([a-z_][A-Za-z0-9_]*[?!]?)\s*\(")
DEF = re.compile(r"^\s*(def|defp|defmacro|defmacrop|defmodule|defprotocol|defimpl)\b")


class IntIdServer(capture.Server):
    """A capture.Server that sends integer request ids offset by 1000000."""

    def __init__(self, argv, log, poll_interval=0.001):
        super().__init__(argv, log, poll_interval=poll_interval)


    def request(self, method, params, timeout=300):
        self.sent += 1
        request_id = 1000000 + self.sent
        self._raw({"jsonrpc": "2.0", "id": request_id, "method": method,
                   "params": params})
        deadline = time.time() + timeout
        while deadline - time.time() > 0:
            with self.lock:
                if request_id in self.responses:
                    return self.responses.pop(request_id)
            if self.proc.poll() is not None:
                raise SystemExit("server exited; see its stderr log")
            time.sleep(self.poll_interval)
        raise SystemExit("timed out waiting for %s" % method)


def parse_tools(specs):
    """Parse repeatable NAME=COMMAND specs into ordered (name, argv) pairs."""
    tools = []
    seen = set()
    for spec in specs:
        name, sep, command = spec.partition("=")
        if not sep or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", name):
            raise SystemExit("tool spec must look like NAME=COMMAND: %r" % spec)
        if name in seen:
            raise SystemExit("duplicate tool name: %s" % name)
        argv = shlex.split(command)
        if not argv:
            raise SystemExit("tool spec has an empty command: %r" % spec)
        seen.add(name)
        tools.append((name, argv))
    return tools


def parse_sites(specs):
    """Parse repeatable NAME=PATH specs into an ordered name to path dict."""
    sites = {}
    for spec in specs:
        name, sep, path = spec.partition("=")
        if not sep or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", name):
            raise SystemExit("sites spec must look like NAME=PATH: %r" % spec)
        if not path.strip():
            raise SystemExit("sites spec has an empty path: %r" % spec)
        if name in sites:
            raise SystemExit("duplicate sites name: %s" % name)
        sites[name] = Path(path)
    return sites


def load_sites(path, root):
    """Load and validate curated probe positions for one corpus."""
    if not path.exists():
        raise SystemExit("sites file missing: %s (regenerate with: cargo run --release --example sites -- %s --probes 60 --out %s)" % (path, root, path))
    data = json.loads(path.read_text())
    sites = data.get("probes") if isinstance(data, dict) else None
    if not isinstance(sites, list) or not sites:
        raise SystemExit("sites file has no probes list: %s" % path)
    bad = []
    counts = {}
    for site in sites:
        try:
            relative = site["file"]
            line = site["line"]
            char = site["char"]
            if not isinstance(relative, str) or not isinstance(line, int) or not isinstance(char, int):
                raise TypeError("file must be a string and line and char must be integers")
        except (KeyError, TypeError):
            bad.append(repr(site))
            continue
        if relative not in counts:
            target = (root / relative).resolve()
            if target.is_file() and root.resolve() in target.parents:
                try:
                    counts[relative] = target.read_text(errors="replace").split("\n")
                except OSError:
                    counts[relative] = None
            else:
                counts[relative] = None
        lines = counts[relative]
        if lines is None or line >= len(lines) or not (line >= 0 and char >= 0) or char > len(lines[line]):
            bad.append("%s:%s:%s" % (relative, line, char))
    if bad:
        raise SystemExit("sites file %s has %d probe(s) outside corpus %s, first: %s" % (path, len(bad), root, bad[0]))
    return sites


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


def wait_ready(server, root, sites, timeout, started, record):
    """Seconds since `started` until some probe returns a non-empty answer.

    Empty and null answers mean the server has not finished indexing, so
    they never end the wait; probes are cycled until one answers or the
    deadline passes. Every attempt is counted in the record cold fields.
    A request that times out is skipped the same way, so one wedged
    probe cannot abort a cold start other probes would answer; a dead
    server process ends the wait at once.
    """
    deadline = started + timeout
    position = 0
    while deadline - time.perf_counter() > 0:
        for offset in range(len(sites)):
            site = sites[(position + offset) % len(sites)]
            remaining = deadline - time.perf_counter()
            if not (remaining > 0):
                return None
            record["cold_asked"] += 1
            try:
                answer = server.references(root, site,
                                           timeout=min(REQUEST_TIMEOUT,
                                                       remaining))
            except SystemExit:
                record["cold_timeouts"] += 1
                if server.proc.poll() is not None:
                    return None
                continue
            if answer:
                return time.perf_counter() - started
            if answer is None:
                record["cold_null"] += 1
            else:
                record["cold_empty"] += 1
        position += len(sites)
        time.sleep(0.2)
    return None


def measure(argv, root, files, sites, cold_rounds, warm_repeats, log,
            timeout):
    """Cold and warm for one tool over one corpus, within `timeout` seconds.

    A watchdog kills the process at the deadline, so a wedged server is
    reported as a timeout rather than blocking the measurement forever.
    """
    record = {"command": argv, "cold_ms": [], "answered_ms": [],
              "asked": 0, "answered": 0, "empty": 0, "null": 0,
              "cold_asked": 0, "cold_empty": 0, "cold_null": 0,
              "cold_timeouts": 0, "cold_rounds_done": 0,
              "error": None, "timed_out": False}
    record["load_before"] = load1()
    started = time.perf_counter()
    deadline = started + timeout
    expired = threading.Event()
    spawned = []
    watchdogs = []

    def kill_server(holder):
        """Kill a server process and every descendant it spawned."""
        descendants = []
        frontier = [holder.proc.pid]
        while frontier:
            pid = frontier.pop()
            listing = subprocess.run(["pgrep", "-P", str(pid)],
                                     capture_output=True, text=True)
            for child in listing.stdout.split():
                try:
                    known = int(child)
                except ValueError:
                    continue
                descendants.append(known)
                frontier.append(known)
        for pid in reversed(descendants):
            try:
                os.kill(pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        try:
            holder.proc.kill()
        except ProcessLookupError:
            pass

    def spawn():
        """A fresh process, killed outright once the deadline passes.

        The kill is what makes the deadline real: a server that stops reading
        stdin blocks inside `initialize` on a full pipe, where no request
        timeout is ever reached.
        """
        holder = IntIdServer(argv, log)
        spawned.append(holder)

        def expire():
            expired.set()
            kill_server(holder)

        watchdog = threading.Timer(max(deadline - time.perf_counter(), 0.1),
                                   expire)
        watchdog.daemon = True
        watchdog.start()
        watchdogs.append(watchdog)
        return holder, watchdog


    def up(server, began):
        """Bring one process up and time it since `began`. Returns seconds, or None."""
        server.initialize(root, files)
        return wait_ready(server, root, sites, deadline - began, began,
                          record)

    began = time.perf_counter()
    server, watchdog = spawn()
    try:
        ready = up(server, began)
        if ready is None:
            record["error"] = ("cold start 1 of %d: no non-empty answer within "
                               "%ds; the engine never finished building -- "
                               "see %s" % (cold_rounds, timeout, log))
            record["samples"] = []
            return record
        record["cold_ms"].append(ready * 1000)
        record["cold_rounds_done"] = 1
        for round_number in range(1, cold_rounds):
            kill_server(server)
            watchdog.cancel()
            began = time.perf_counter()
            server, watchdog = spawn()
            ready = up(server, began)
            if ready is None:
                record["error"] = ("cold start %d of %d: no non-empty answer "
                                   "within %ds" % (round_number + 1,
                                                  cold_rounds, timeout))
                break
            record["cold_ms"].append(ready * 1000)
            record["cold_rounds_done"] = round_number + 1
        if ready is None:
            record["samples"] = []
            return record
        samples = []
        record["samples"] = samples
        stop = False
        for _ in range(warm_repeats):
            if stop:
                break
            row = []
            for site in sites:
                if time.perf_counter() > deadline:
                    record["error"] = ("warm pass reached the %ds deadline "
                                       "after %d of %d repeats"
                                       % (timeout, len(samples),
                                          warm_repeats))
                    stop = True
                    break
                began = time.perf_counter()
                answer = server.references(root, site,
                                           timeout=REQUEST_TIMEOUT)
                elapsed = (time.perf_counter() - began) * 1000
                row.append(elapsed if answer else None)
                record["asked"] += 1
                if answer:
                    record["answered"] += 1
                    record["answered_ms"].append(elapsed)
                elif answer is None:
                    record["null"] += 1
                else:
                    record["empty"] += 1
            if not stop:
                samples.append(row)
    except SystemExit as failure:
        record["error"] = str(failure)
    except Exception as failure:
        record["error"] = "%s: %s" % (type(failure).__name__, failure)
    finally:
        expired.set()
        for timer in watchdogs:
            timer.cancel()
        for holder in spawned:
            kill_server(holder)
        record["elapsed_s"] = time.perf_counter() - started
        record["timed_out"] = record["elapsed_s"] >= timeout
        if record["timed_out"] and not record["cold_ms"]:
            record["error"] = ("TIMEOUT after %ds with %d files open; no "
                               "non-empty answer -- see %s"
                               % (timeout, len(files), log))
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


def bootstrap_ci(values, confidence, draws, seed=1729):
    """Percentile bootstrap CI for the median of `values`; None if empty."""
    if not values:
        return None
    if len(values) == 1:
        return values[0], values[0]
    rng = random.Random(seed)
    estimates = [median([values[rng.randrange(len(values))]
                         for _ in values]) for _ in range(draws)]
    alpha = (1.0 - confidence) / 2
    return percentile(estimates, alpha), percentile(estimates, 1 - alpha)


def ci_dict(values, confidence, draws):
    interval = bootstrap_ci(values, confidence, draws)
    if interval is None:
        return None
    return {"confidence": confidence, "bootstrap": draws,
            "lower_ms": interval[0], "upper_ms": interval[1]}


def paired_comparison(bestowen_values, other_values, confidence, draws,
                      min_effect_ms):
    """Median paired difference (bestowen minus other) with a bootstrap CI.

    Negative means bestowen is faster. A verdict needs at least two shared
    probes (one probe gives a degenerate interval), an interval excluding
    zero, and a median difference clearing the minimum effect.
    """
    differences = [b - o for b, o in zip(bestowen_values, other_values)]
    interval = bootstrap_ci(differences, confidence, draws, seed=7331)
    median_diff = median(differences)
    verdict = "not_distinguishable"
    if interval is not None and len(differences) >= 2:
        lower, upper = interval
        if 0 > upper and -min_effect_ms >= median_diff:
            verdict = "win"
        elif lower > 0 and median_diff >= min_effect_ms:
            verdict = "loss"
    return {"median_diff_ms": median_diff,
            "ci": ({"confidence": confidence, "bootstrap": draws,
                    "lower_ms": interval[0], "upper_ms": interval[1]}
                   if interval else None),
            "n": len(differences), "min_effect_ms": min_effect_ms,
            "verdict": verdict}


def per_probe(record):
    """Median across repeats for each probe; None where it went unanswered."""
    rows = record.get("samples") or []
    if not rows:
        return []
    return [median([row[index] for row in rows if row[index] is not None])
            if any(row[index] is not None for row in rows) else None
            for index in range(len(rows[0]))]


def shared_all(records):
    """Probe indexes answered non-empty by every measured tool, with medians.

    Two medians over two different subsets are not a comparison. Tools with
    no warm samples are excluded here and reported as missing above.
    """
    measured = {}
    for name, record in records.items():
        values = per_probe(record)
        if values:
            measured[name] = values
    if not measured:
        return [], {}
    indexes = []
    for index in range(len(next(iter(measured.values())))):
        answered_everywhere = True
        for values in measured.values():
            if values[index] is None:
                answered_everywhere = False
        if answered_everywhere:
            indexes.append(index)
    return indexes, measured


def show(name, record):
    """One row per tool. `FAILED` is a missing measurement, not a fast one."""
    if not record["asked"] and not record["cold_ms"]:
        label = "TIMEOUT" if record.get("timed_out") else "FAILED"
        return "  %-9s %-8s %s" % (name, label,
                                   record["error"] or "no non-empty answer")
    warm = record["answered_ms"]
    line = "  %-9s cold %-34s warm %-34s p95 %-26s answered %d/%d empty %d null %d" % (
        name,
        stat(record["cold_ms"], 0),
        stat(warm),
        "%.1f ms" % percentile(warm, 0.95) if warm else "n/a",
        record["answered"], record["asked"], record["empty"],
        record["null"])
    if record["error"]:
        line += "\n             [partial: " + record["error"] + "]"
    return line


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--tool", action="append", required=True,
                        help="NAME=COMMAND, repeatable; COMMAND is split "
                             "with shlex.split, so quote arguments or "
                             "environment assignments inside it")
    parser.add_argument("--corpus", action="append", default=[],
                        required=True)
    parser.add_argument("--sites", action="append", default=[],
                        help="NAME=PATH, repeatable; curated probe positions "
                             "for the corpus whose basename is NAME, used "
                             "instead of generated positions")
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
    parser.add_argument("--bootstrap", type=int, default=2000,
                        help="bootstrap resamples behind every confidence "
                             "interval")
    parser.add_argument("--confidence", type=float, default=0.95,
                        help="confidence level in (0, 1), e.g. 0.95")
    parser.add_argument("--min-effect-ms", type=float, default=0.5,
                        help="minimum median paired difference, in ms, "
                             "for a win or loss to be published")
    arguments = parser.parse_args()
    if (not arguments.confidence > 0 or arguments.confidence >= 1
            or 0 >= arguments.bootstrap or 0 > arguments.min_effect_ms):
        raise SystemExit("need 0 --confidence 1 exclusive, --bootstrap "
                         "and --min-effect-ms non-negative, bootstrap at least 1")
    tools = parse_tools(arguments.tool)
    sites_map = parse_sites(arguments.sites)
    corpus_names = [Path(c).resolve().name for c in arguments.corpus]
    unmatched = [name for name in sites_map if name not in corpus_names]
    if unmatched:
        raise SystemExit("--sites name(s) match no corpus basename %s: %s" % (corpus_names, unmatched))
    if sites_map and len(set(corpus_names)) != len(corpus_names):
        raise SystemExit("--sites maps by corpus basename but corpus basenames repeat: %s" % corpus_names)

    logs = Path(arguments.logs)
    logs.mkdir(parents=True, exist_ok=True)
    report = {"tool_names": [name for name, argv in tools],
              "sites_files": {name: str(path) for name, path in sites_map.items()},
              "cold_rounds": arguments.cold_rounds,
              "warm_repeats": arguments.warm_repeats,
              "confidence": arguments.confidence,
              "bootstrap": arguments.bootstrap,
              "min_effect_ms": arguments.min_effect_ms, "corpora": []}
    failed = 0
    wins = losses = undecided = 0

    for corpus in arguments.corpus:
        root = Path(corpus).resolve()
        files = sources(root)
        site_path = sites_map.get(root.name)
        if site_path is not None:
            sites = load_sites(site_path, root)
        else:
            sites = probes(root, files, arguments.probes)
        opened = list(files)
        known = {path.resolve() for path in files}
        for site in sites:
            probe_path = root / site["file"]
            key = probe_path.resolve()
            if key not in known:
                known.add(key)
                opened.append(probe_path)
        print("\ncorpus %s -- %d .ex files, %d probe positions"
              % (root, len(files), len(sites)))
        if site_path is not None:
            print("  probe positions from %s" % site_path)
        if len(opened) != len(files):
            print("  opening %d files including every probe file" % len(opened))
        if not files or not sites:
            print("  SKIPPED: no Elixir sources or no call sites to probe")
            failed += 1
            continue
        entry = {"root": str(root), "files": len(files),
                 "opened_files": len(opened),
                 "probe_file": str(site_path) if site_path else None,
                 "probe_positions": sites, "tools": {}}
        for name, argv in tools:
            print("  %s: %d cold starts (fresh process each), then the %d "
                  "probe positions asked %d times"
                  % (name, arguments.cold_rounds, len(sites),
                     arguments.warm_repeats))
            record = measure(argv, root, opened, sites, arguments.cold_rounds,
                             arguments.warm_repeats,
                             str(logs / ("%s-%s.log" % (name, root.name))),
                             arguments.timeout)
            entry["tools"][name] = record
            print(show(name, record))
            if not record["asked"] and not record["cold_ms"]:
                failed += 1
        indexes, measured = shared_all(entry["tools"])
        entry["shared_probe_indexes"] = indexes
        entry["shared"] = {}
        entry["cold"] = {}
        for cold_name, cold_record in entry["tools"].items():
            if cold_record["cold_ms"]:
                entry["cold"][cold_name] = {
                    "median_ms": median(cold_record["cold_ms"]),
                    "ci": ci_dict(cold_record["cold_ms"],
                                  arguments.confidence,
                                  arguments.bootstrap),
                    "n": len(cold_record["cold_ms"]),
                    "values_ms": cold_record["cold_ms"]}
        entry["paired"] = {}
        if indexes and "bestowen" in measured:
            for other_name, other_values in measured.items():
                if other_name == "bestowen":
                    continue
                entry["paired"][other_name] = paired_comparison(
                    [measured["bestowen"][i] for i in indexes],
                    [other_values[i] for i in indexes],
                    arguments.confidence, arguments.bootstrap,
                    arguments.min_effect_ms)
        verdicts = [p["verdict"] for p in entry["paired"].values()]
        entry["wins"] = verdicts.count("win")
        entry["losses"] = verdicts.count("loss")
        entry["not_distinguishable"] = verdicts.count("not_distinguishable")
        wins += entry["wins"]
        losses += entry["losses"]
        undecided += entry["not_distinguishable"]
        if indexes:
            for shared_name, values_all in measured.items():
                shared_values = []
                for i in indexes:
                    shared_values.append(values_all[i])
                entry["shared"][shared_name] = {
                    "median_ms": median(shared_values),
                    "ci": ci_dict(shared_values, arguments.confidence,
                                  arguments.bootstrap),
                    "min_ms": min(shared_values),
                    "max_ms": max(shared_values),
                    "n": len(shared_values),
                    "values_ms": shared_values}
            print("  the %d probe(s) every measured tool answered -- the only"
                  % len(indexes))
            print("  fair comparison, since rows above are over subsets:")
            for shared_name in entry["shared"]:
                shared = entry["shared"][shared_name]
                line = "    %-12s %s" % (shared_name,
                                        stat(shared["values_ms"]))
                if shared["ci"]:
                    line += "  CI [%.1f, %.1f] ms" % (
                        shared["ci"]["lower_ms"], shared["ci"]["upper_ms"])
                print(line)
            for other_name, paired in entry["paired"].items():
                label = {"win": "bestowen faster (win)",
                         "loss": "bestowen slower (loss)"}.get(
                             paired["verdict"], "not distinguishable")
                ci = paired["ci"]
                print("    vs %-10s median paired diff %+.1f ms, "
                      "%g%% CI [%+.1f, %+.1f] ms over %d shared probes -- %s"
                      % (other_name, paired["median_diff_ms"],
                         arguments.confidence * 100,
                         ci["lower_ms"], ci["upper_ms"], paired["n"], label))
        else:
            print("  no probe was answered by every measured tool here, so")
            print("  there is no shared latency comparison on this corpus.")
        if entry["cold"]:
            print("  cold starts, kept separate from warm (no verdict):")
            for cold_name, cold in entry["cold"].items():
                line = "    %-12s median %.0f ms (n=%d)" % (
                    cold_name, cold["median_ms"], cold["n"])
                if cold["ci"]:
                    line += "  CI [%.0f, %.0f] ms" % (
                        cold["ci"]["lower_ms"], cold["ci"]["upper_ms"])
                print(line)
        report["corpora"].append(entry)

    report["wins"] = wins
    report["losses"] = losses
    report["not_distinguishable"] = undecided
    Path(arguments.out).write_text(json.dumps(report, indent=2) + "\n")
    print("\nraw numbers: " + arguments.out)
    print("missing comparisons: %d" % failed)
    print("wins: %d  losses: %d  not_distinguishable: %d"
          % (wins, losses, undecided))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())