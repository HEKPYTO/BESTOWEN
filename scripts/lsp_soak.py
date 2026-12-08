#!/usr/bin/env python3
"""Soak one LSP server over a real corpus: many edits, queries, a rename, a restart.

    scripts/lsp_soak.py CORPUS [--cycles N] [--queries Q] [--binary PATH]
    scripts/lsp_soak.py CORPUS --clients N --duration SECONDS [--json PATH]

Duration mode (either --clients or --duration given; the other defaults to
2 clients / 60 seconds) spawns N independent server/client pairs in threads
over the same opened corpus. Each pair continuously toggles a real didChange
edit on the probe file and runs Q query rounds until the deadline, then does
the rename-and-restart proof. Per-client and aggregate p50/p95, RSS growth
against the bound, periodic RSS samples (--sample-seconds) with a
least-squares slope in MiB/hour, crashes, empty answers and restarts are
printed and, with --json, written as JSON. --max-rss-mib bounds sampled
peak RSS and --max-leak-mib-per-hour bounds the slope. --crash-recovery
kills each server after the loop, waits for the exit, then requires a fresh
server to answer all four features. --memory-pressure-mib sends each server
a padded copy of the probe definition file of at least that many MiB by
didChange, requires all four features while the pressure text is held,
samples RSS under the same bounds, then restores the exact prior text.
Either flag also selects duration mode. Any crash (outside the deliberate
crash-recovery kill), timeout, empty answer or RSS breach (growth, peak or
slope) sets the shared stop flag (fail-fast) and exits 1. With neither
--clients nor --duration (nor a RSS bound or stress flag) the original
single-client cycle semantics below are unchanged.

One server is started and every project source is opened. Each cycle sends a
real didChange edit (a trailing comment toggled on the probe file), then Q
query rounds of references, definition, hover and documentSymbol at a probe
whose caller and definition both exist in the source text, so an empty answer
is a failure and not an absence of targets. The probe declaration is then
renamed across the corpus by didChange (never by writing files), renamed
back, and the server is restarted and asked again. Server RSS is sampled
before and after the cycles; growth past the printed bound fails the run.
Exits 1 on crash, timeout, empty answer or RSS growth; 2 when the corpus or
binary cannot be tested at all. --selftest drives a fake server at the
process boundary over a tiny fixture; the corpus path always uses the real
binary named by --binary.
"""
import argparse
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from measure_lsp import Server, percentile, sources

MARKER = "# bestowen-soak cycle\n"
DEF_RE = re.compile(r"^\s*def\s+([a-z_][a-z0-9_]*[?!]?)\b")
CALL_RE = re.compile(r"([a-z_][a-z0-9_]*[?!]?)\s*\(")
FEATURES = ("references", "definition", "hover", "documentSymbol")
DEFAULT_CLIENTS = 2
DEFAULT_DURATION_SECONDS = 60.0


class SoakError(Exception):
    pass


class EmptyAnswer(SoakError):
    pass


class SoakServer(Server):
    """measure_lsp.Server plus a deadline, so a hang or a dead server is a
    failure here rather than an infinite wait."""

    def __init__(self, binary, timeout):
        self.timeout = timeout
        super().__init__(binary)

    def await_reply(self, ident):
        deadline = time.time() + self.timeout
        while ident not in self.replies:
            code = self.proc.poll()
            if code is not None:
                raise SoakError(f"server exited rc={code} awaiting id={ident}")
            if time.time() > deadline:
                raise SoakError(f"timeout after {self.timeout:.0f}s awaiting id={ident}")
            time.sleep(0.001)
        return self.replies.pop(ident)

    def send(self, payload):
        """Bounded non-blocking send with the same deadline as await_reply.

        measure_lsp.Server.send flushes a buffered writer, which blocks
        forever when the pipe fills because the server stopped reading
        stdin. Writing the frame with os.write on a non-blocking fd turns
        that hang into a timeout. open_file and edit below call send, so
        didOpen and didChange take the bounded path too.
        """
        body = json.dumps(payload).encode()
        frame = b"Content-Length: %d\r\n\r\n" % len(body) + body
        fd = self.proc.stdin.fileno()
        os.set_blocking(fd, False)
        view = memoryview(frame)
        deadline = time.time() + self.timeout
        while view:
            code = self.proc.poll()
            if code is not None:
                raise SoakError(
                    f"server exited rc={code} sending {payload.get('method')}")
            try:
                view = view[os.write(fd, view):]
            except BlockingIOError:
                if time.time() > deadline:
                    raise SoakError(
                        f"timeout after {self.timeout:.0f}s sending "
                        f"{payload.get('method')} (server stopped reading stdin)")
                time.sleep(0.001)

    def open_file(self, path):
        super().open_file(path)

    def edit(self, path, text, version):
        super().edit(path, text, version)


class Client:
    """A SoakServer with timed requests, versions and an in-memory text mirror.
    The corpus on disk is never written; every edit goes through didChange."""

    def __init__(self, binary, timeout, root, files):
        self.server = SoakServer(binary, timeout)
        self.ident = 100
        self.versions = {}
        self.texts = {p: p.read_text(errors="replace") for p in files}
        try:
            self.server.initialize(root)
            for path in files:
                self.server.open_file(path)
                self.versions[path] = 1
        except BaseException:
            self.server.proc.kill()
            raise

    def close(self):
        try:
            self.server.shutdown()
        except Exception:
            pass
        if self.server.proc.poll() is None:
            self.server.proc.kill()

    def request(self, method, params):
        self.ident += 1
        started = time.perf_counter()
        try:
            self.server.send({"jsonrpc": "2.0", "id": self.ident,
                              "method": method, "params": params})
        except (BrokenPipeError, OSError) as exc:
            raise SoakError(f"send failed for {method}: {exc}") from exc
        message = self.server.await_reply(self.ident)
        ms = (time.perf_counter() - started) * 1000
        if "error" in message:
            raise SoakError(f"{method} returned an error: {message['error']}")
        return message.get("result"), ms

    def position(self, method, path, line, char, extra=None):
        params = {"textDocument": {"uri": path.as_uri()},
                  "position": {"line": line, "character": char}}
        params.update(extra or {})
        return self.request(method, params)

    def edit(self, path, text):
        self.versions[path] = self.versions.get(path, 1) + 1
        self.texts[path] = text
        self.server.edit(path, text, self.versions[path])

    def alive(self):
        code = self.server.proc.poll()
        if code is not None:
            raise SoakError(f"server exited rc={code}")


def rss_mib(pid):
    """Resident set in MiB from ps, or None when ps cannot report it."""
    try:
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                             capture_output=True, text=True, timeout=10)
        return int(out.stdout.split()[0]) / 1024
    except (OSError, ValueError, IndexError, subprocess.SubprocessError):
        return None


def find_candidates(texts):
    """Probe candidates: a public def plus a caller in a different file.

    Caller tokens are word-paren matches with the definition site itself
    excluded. Only name-paren call sites count, so bare calls with no paren
    are invisible here; that is the conservative direction, since a candidate
    must also answer non-empty on the real server during warmup.
    """
    defs = {}
    callers = {}
    for path, text in texts.items():
        for lineno, line in enumerate(text.splitlines()):
            found = DEF_RE.match(line)
            if found and found.group(1) != "unquote":
                defs.setdefault(found.group(1), []).append(
                    (path, lineno, found.start(1)))
            for match in CALL_RE.finditer(line):
                if line[:match.start(1)].rstrip().endswith(("def", "defp")):
                    continue
                callers.setdefault(match.group(1), []).append(
                    (path, lineno, match.start(1)))
    candidates = []
    for name, sites in callers.items():
        for def_path, def_line, def_char in defs.get(name, []):
            cross = [s for s in sites if s[0] != def_path]
            if cross:
                candidates.append({
                    "name": name, "def_path": def_path, "def_line": def_line,
                    "def_char": def_char, "caller": cross[0],
                    "caller_files": sorted({s[0] for s in sites}),
                    "n_callers": len(sites)})
                break
    candidates.sort(key=lambda c: (-c["n_callers"], c["name"]))
    return candidates


def hover_text(result):
    if not result:
        return ""
    if isinstance(result, list):
        return "".join(hover_text(item) for item in result)
    contents = result.get("contents") if isinstance(result, dict) else None
    if isinstance(contents, dict):
        return str(contents.get("value") or "")
    if isinstance(contents, str):
        return contents
    if isinstance(result, dict):
        return str(result.get("value") or "")
    return ""


def symbol_names(symbols):
    for symbol in symbols or []:
        if isinstance(symbol, dict):
            yield symbol.get("name")
            yield from symbol_names(symbol.get("children"))


def check_all(client, probe, latencies=None):
    """Ask all four features at the probe; EmptyAnswer names the culprit."""
    caller_path, caller_line, caller_char = probe["caller"]

    def record(feature, ms):
        if latencies is not None:
            latencies[feature].append(ms)

    result, ms = client.position(
        "textDocument/references", caller_path, caller_line, caller_char,
        {"context": {"includeDeclaration": False}})
    record("references", ms)
    if not result:
        raise EmptyAnswer("references answered empty at a known caller")
    result, ms = client.position(
        "textDocument/definition", caller_path, caller_line, caller_char)
    record("definition", ms)
    if not result:
        raise EmptyAnswer("definition answered empty at a known caller")
    result, ms = client.position(
        "textDocument/hover", caller_path, caller_line, caller_char)
    record("hover", ms)
    if not hover_text(result):
        raise EmptyAnswer("hover answered empty at a known caller")
    result, ms = client.request("textDocument/documentSymbol", {
        "textDocument": {"uri": probe["def_path"].as_uri()}})
    record("documentSymbol", ms)
    if probe["name"] not in set(symbol_names(result)):
        raise EmptyAnswer(
            f"documentSymbol does not list {probe['name']} in its def file")


def rename_phase(client, probe, texts):
    """Rename the probe declaration by didChange only, verify, rename back.

    Only definition-head and name-paren call sites are rewritten, which is
    the rename a client can defend from source text alone. Line numbers do
    not move, so the probe position stays valid under the new name.
    """
    old = probe["name"]
    new = old + "_soak"
    while any(re.search(rf"\b{re.escape(new)}\b", t) for t in texts.values()):
        new += "_soak"
    touched = [probe["def_path"]] + [
        p for p in probe["caller_files"] if p != probe["def_path"]]
    originals = {}
    call_re = re.compile(rf"\b{re.escape(old)}(?=\s*\()")
    def_re = re.compile(rf"(\bdef\s+){re.escape(old)}\b")
    for path in touched:
        originals[path] = client.texts[path]
        renamed = def_re.sub(lambda m: m.group(1) + new, client.texts[path])
        renamed = call_re.sub(new, renamed)
        client.edit(path, renamed)
    renamed_probe = dict(probe)
    renamed_probe["name"] = new
    try:
        check_all(client, renamed_probe)
    finally:
        for path in touched:
            client.edit(path, originals[path])
    return new, len(touched)


def _latency_stats(samples):
    if not samples:
        return {"n": 0, "p50_ms": None, "p95_ms": None, "max_ms": None}
    return {"n": len(samples), "p50_ms": percentile(samples, 0.5),
            "p95_ms": percentile(samples, 0.95), "max_ms": max(samples)}


def _fmt_mib(value):
    return f"{value:.1f}" if value is not None else "unmeasured"

def _rss_slope_mib_per_hour(samples):
    """Least-squares RSS slope in MiB/hour over periodic samples.

    Each sample is {"t_s": seconds since run start, "rss_mib": MiB}.
    Returns None with fewer than two samples or zero time spread.
    """
    n = len(samples)
    if 2 > n:
        return None
    sx = sum(s["t_s"] for s in samples)
    sy = sum(s["rss_mib"] for s in samples)
    sxx = sum(s["t_s"] * s["t_s"] for s in samples)
    sxy = sum(s["t_s"] * s["rss_mib"] for s in samples)
    denom = n * sxx - sx * sx
    if 0 == denom:
        return None
    return ((n * sxy - sx * sy) / denom) * 3600.0


def _pressure_text(text, mib):
    head = "\n# bestowen-soak pressure "
    padding = int(mib * 1024 * 1024) - len(head)
    return text + head + ("x" * max(0, padding)) + "\n"


def _wait_for_exit(proc, timeout):
    deadline = time.monotonic() + timeout
    while deadline > time.monotonic():
        if proc.poll() is not None:
            return True
        time.sleep(0.01)
    return proc.poll() is not None


def _run_duration(root, binary, queries, timeout, max_growth_mib,
                  clients_n, duration, json_path, max_rss_mib=None,
                  max_leak_mib_per_hour=None, sample_seconds=10.0,
                  crash_recovery=False, memory_pressure_mib=None):
    """N threads, each with its own server/client pair, until a deadline."""
    files = sources(root)
    if not files:
        print(f"lsp_soak: no Elixir sources under {root}", file=sys.stderr)
        return 2
    disk_texts = {p: p.read_text(errors="replace") for p in files}
    candidates = find_candidates(disk_texts)
    if not candidates:
        print(f"lsp_soak: no def with a cross-file caller under {root}",
              file=sys.stderr)
        return 2
    print(f"lsp_soak: {root} files={len(files)} binary={binary} "
          f"clients={clients_n} duration={duration:.0f}s "
          f"queries={queries} timeout={timeout:.0f}s "
          f"crash_recovery={crash_recovery} "
          f"memory_pressure_mib={memory_pressure_mib}")
    print(f"rss bound: growth at most {max_growth_mib:.0f} MiB per client, "
          f"peak at most {max_rss_mib} MiB, leak slope at most "
          f"{max_leak_mib_per_hour} MiB/h, sampled every {sample_seconds:.3g}s")
    started = time.monotonic()
    stop = threading.Event()
    clients = []
    stats = []
    probe = None
    exit_code = 0
    try:
        clients = [Client(binary, timeout, root, files)
                   for _ in range(clients_n)]
        last_empty = None
        for candidate in candidates[:25]:
            try:
                check_all(clients[0], candidate)
            except EmptyAnswer as exc:
                last_empty = exc
                continue
            probe = candidate
            break
        if probe is None:
            print(f"lsp_soak: no candidate answered all four features; "
                  f"last empty: {last_empty}", file=sys.stderr)
            exit_code = 2
        else:
            caller_path, caller_line, _ = probe["caller"]
            print(f"probe: {probe['name']} def "
                  f"{probe['def_path'].relative_to(root)}:{probe['def_line'] + 1} "
                  f"caller {caller_path.relative_to(root)}:{caller_line + 1} "
                  f"callers={probe['n_callers']}")
            stats = [{"id": i, "cycles": 0, "queries": 0, "crashes": 0,
                      "empty_answers": 0, "restarts": 0, "error": None,
                      "crash_recoveries": 0, "memory_pressure_mib": 0.0,
                      "rss_before_mib": None, "rss_after_mib": None,
                      "rss_peak_mib": None, "rss_samples": [],
                      "_latencies": {f: [] for f in FEATURES}}
                     for i in range(clients_n)]
            deadline = time.monotonic() + duration

            def worker(idx, client):
                st = stats[idx]
                latencies = st["_latencies"]
                restarted = None
                run_start = None
                try:
                    # Warm up first, like cycle mode: the first query pays
                    # lazy indexing, which must not pollute latencies or
                    # inflate RSS growth measured from rss_before.
                    check_all(client, probe)
                    st["rss_before_mib"] = rss_mib(client.server.proc.pid)
                    st["rss_peak_mib"] = st["rss_before_mib"]
                    run_start = time.monotonic()
                    last_rss = run_start

                    def sample_rss():
                        rss = rss_mib(client.server.proc.pid)
                        if rss is None:
                            return
                        st["rss_samples"].append(
                            {"t_s": round(time.monotonic() - run_start, 3),
                             "rss_mib": rss})
                        peak = st["rss_peak_mib"]
                        st["rss_peak_mib"] = rss if peak is None else max(peak, rss)
                        if max_rss_mib is not None and rss > max_rss_mib:
                            raise SoakError(
                                f"rss peak {rss:.1f} MiB exceeds bound "
                                f"{max_rss_mib:.0f} MiB")
                        if (st["rss_before_mib"] is not None
                                and rss - st["rss_before_mib"] > max_growth_mib):
                            raise SoakError(
                                f"rss growth {rss - st['rss_before_mib']:.1f} MiB "
                                f"exceeds bound {max_growth_mib:.0f} MiB")

                    if st["rss_before_mib"] is not None:
                        st["rss_samples"].append(
                            {"t_s": 0.0, "rss_mib": st["rss_before_mib"]})
                        if (max_rss_mib is not None
                                and st["rss_before_mib"] > max_rss_mib):
                            raise SoakError(
                                f"rss peak {st['rss_before_mib']:.1f} MiB "
                                f"exceeds bound {max_rss_mib:.0f} MiB")
                    def_path = probe["def_path"]
                    while not stop.is_set() and deadline > time.monotonic():
                        current = client.texts[def_path]
                        toggled = current[:-len(MARKER)] \
                            if current.endswith(MARKER) else current + MARKER
                        client.edit(def_path, toggled)
                        for _round in range(queries):
                            if stop.is_set():
                                break
                            check_all(client, probe, latencies)
                            st["queries"] += 1
                        st["cycles"] += 1
                        client.alive()
                        now = time.monotonic()
                        if now - last_rss >= sample_seconds:
                            last_rss = now
                            sample_rss()
                    if memory_pressure_mib and not stop.is_set():
                        pre_pressure = client.texts[def_path]
                        client.edit(def_path, _pressure_text(pre_pressure, memory_pressure_mib))
                        try:
                            check_all(client, probe, latencies)
                            st["queries"] += 1
                            sample_rss()
                        finally:
                            client.edit(def_path, pre_pressure)
                        check_all(client, probe)
                        st["memory_pressure_mib"] = memory_pressure_mib
                    st["rss_after_mib"] = rss_mib(client.server.proc.pid)
                    if st["rss_after_mib"] is not None:
                        final_rss = st["rss_after_mib"]
                        st["rss_samples"].append(
                            {"t_s": round(time.monotonic() - run_start, 3),
                             "rss_mib": final_rss})
                        peak = st["rss_peak_mib"]
                        st["rss_peak_mib"] = (final_rss if peak is None
                                               else max(peak, final_rss))
                    if stop.is_set():
                        return
                    if crash_recovery:
                        client.server.proc.kill()
                        if not _wait_for_exit(client.server.proc, timeout):
                            raise SoakError("server did not exit after kill for crash recovery")
                        client = Client(binary, timeout, root, files)
                        check_all(client, probe)
                        st["crash_recoveries"] += 1
                    rename_phase(client, probe, disk_texts)
                    check_all(client, probe)
                    client.close()
                    restarted = Client(binary, timeout, root, files)
                    check_all(restarted, probe)
                    st["restarts"] += 1
                    restarted.close()
                    restarted = None
                except EmptyAnswer as exc:
                    st["empty_answers"] += 1
                    st["error"] = str(exc)
                    stop.set()
                except SoakError as exc:
                    st["error"] = str(exc)
                    if "exited" in str(exc):
                        st["crashes"] += 1
                    stop.set()
                except Exception as exc:
                    st["error"] = f"{type(exc).__name__}: {exc}"
                    st["crashes"] += 1
                    stop.set()
                finally:
                    if st["rss_after_mib"] is None and client.server.proc.poll() is None:
                        st["rss_after_mib"] = rss_mib(client.server.proc.pid)
                    if (run_start is not None
                            and st["rss_after_mib"] is not None):
                        elapsed_t = round(time.monotonic() - run_start, 3)
                        samples = st["rss_samples"]
                        if not samples or elapsed_t > samples[-1]["t_s"]:
                            samples.append({"t_s": elapsed_t,
                                            "rss_mib": st["rss_after_mib"]})
                    if restarted is not None:
                        restarted.close()
                    if client.server.proc.poll() is None:
                        client.server.proc.kill()

            threads = [threading.Thread(target=worker, args=(i, c), daemon=True)
                       for i, c in enumerate(clients)]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
    except SoakError as exc:
        print(f"soak: FAIL {exc}", file=sys.stderr)
        exit_code = 1
    finally:
        for client in clients:
            if client.server.proc.poll() is None:
                client.server.proc.kill()
    elapsed = time.monotonic() - started
    public = []
    failed = exit_code != 0
    for st in stats:
        before = st["rss_before_mib"]
        after = st["rss_after_mib"]
        peak = st["rss_peak_mib"]
        row = {k: v for k, v in st.items() if k != "_latencies"}
        row["rss_growth_mib"] = after - before if before is not None and after is not None else None
        row["rss_peak_growth_mib"] = peak - before if before is not None and peak is not None else None
        slope = _rss_slope_mib_per_hour(st["rss_samples"])
        row["rss_slope_mib_per_hour"] = slope
        row["latencies"] = {f: _latency_stats(st["_latencies"][f]) for f in FEATURES}
        public.append(row)
        if st["error"] or st["empty_answers"] or st["crashes"]:
            failed = True
        for growth in (row["rss_growth_mib"], row["rss_peak_growth_mib"]):
            if growth is not None and growth > max_growth_mib:
                failed = True
        if peak is not None and max_rss_mib is not None and peak > max_rss_mib:
            failed = True
        if (slope is not None and max_leak_mib_per_hour is not None
                and slope > max_leak_mib_per_hour):
            failed = True
        print(f"client {st['id']}: cycles={st['cycles']} queries={st['queries']} "
              f"crashes={st['crashes']} empty_answers={st['empty_answers']} "
              f"restarts={st['restarts']} crash_recoveries={st['crash_recoveries']} "
              f"memory_pressure_mib={st['memory_pressure_mib']:.3g} "
              f"rss_before={_fmt_mib(before)} MiB "
              f"rss_after={_fmt_mib(after)} MiB rss_growth={_fmt_mib(row['rss_growth_mib'])} MiB "
              f"rss_peak={_fmt_mib(peak)} MiB "
              f"rss_slope={_fmt_mib(slope) if slope is None else format(slope, '.2f')} MiB/h "
              f"rss_samples={len(st['rss_samples'])}"
              + (f" error={st['error']}" if st["error"] else ""))
        for feature in FEATURES:
            s = row["latencies"][feature]
            if s["n"]:
                print(f"client {st['id']} {feature}: n={s['n']} "
                      f"p50 {s['p50_ms']:.2f} ms p95 {s['p95_ms']:.2f} ms "
                      f"max {s['max_ms']:.2f} ms")
    pooled = {f: [ms for st in stats for ms in st["_latencies"][f]] for f in FEATURES}
    aggregate = {
        "clients": clients_n,
        "cycles": sum(r["cycles"] for r in public),
        "queries": sum(r["queries"] for r in public),
        "crashes": sum(r["crashes"] for r in public),
        "empty_answers": sum(r["empty_answers"] for r in public),
        "restarts": sum(r["restarts"] for r in public),
        "crash_recoveries": sum(r["crash_recoveries"] for r in public),
        "memory_pressure_mib_per_client": memory_pressure_mib,
        "elapsed_seconds": elapsed,
        "latencies": {f: _latency_stats(pooled[f]) for f in FEATURES},
    }
    if stats:
        print(f"aggregate: clients={clients_n} cycles={aggregate['cycles']} "
              f"queries={aggregate['queries']} crashes={aggregate['crashes']} "
              f"empty_answers={aggregate['empty_answers']} restarts={aggregate['restarts']} "
              f"crash_recoveries={aggregate['crash_recoveries']} "
              f"elapsed={elapsed:.1f}s")
        for feature in FEATURES:
            s = aggregate["latencies"][feature]
            if s["n"]:
                print(f"aggregate {feature}: n={s['n']} "
                      f"p50 {s['p50_ms']:.2f} ms p95 {s['p95_ms']:.2f} ms "
                      f"max {s['max_ms']:.2f} ms")
    if failed and exit_code == 0:
        exit_code = 1
    if json_path:
        result = {
            "mode": "duration",
            "clients_requested": clients_n,
            "duration_seconds": duration,
            "elapsed_seconds": elapsed,
            "queries_per_cycle": queries,
            "timeout_seconds": timeout,
            "rss_bound_mib_per_client": max_growth_mib,
            "max_rss_mib": max_rss_mib,
            "max_leak_mib_per_hour": max_leak_mib_per_hour,
            "sample_seconds": sample_seconds,
            "crash_recovery": crash_recovery,
            "memory_pressure_mib_per_client": memory_pressure_mib,
            "probe": ({"name": probe["name"]} if probe else None),
            "clients": public,
            "aggregate": aggregate,
            "pass": exit_code == 0,
            "exit_code": exit_code,
        }
        path = pathlib.Path(json_path)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(result, indent=2) + "\n")
        print(f"json: {path}")
    print("soak: FAIL" if exit_code else "soak: PASS")
    return exit_code


def run(root, binary, cycles, queries, timeout, max_growth_mib,
        clients=1, duration=None, json_path=None, max_rss_mib=None,
        max_leak_mib_per_hour=None, sample_seconds=10.0,
        crash_recovery=False, memory_pressure_mib=None):
    if duration is not None or clients != 1 or crash_recovery or memory_pressure_mib:
        return _run_duration(root, binary, queries, timeout, max_growth_mib,
                             clients,
                             duration if duration is not None else DEFAULT_DURATION_SECONDS,
                             json_path, max_rss_mib=max_rss_mib,
                             max_leak_mib_per_hour=max_leak_mib_per_hour,
                             sample_seconds=sample_seconds,
                             crash_recovery=crash_recovery,
                             memory_pressure_mib=memory_pressure_mib)
    files = sources(root)
    if not files:
        print(f"lsp_soak: no Elixir sources under {root}", file=sys.stderr)
        return 2
    disk_texts = {p: p.read_text(errors="replace") for p in files}
    candidates = find_candidates(disk_texts)
    if not candidates:
        print(f"lsp_soak: no def with a cross-file caller under {root}",
              file=sys.stderr)
        return 2
    print(f"lsp_soak: {root} files={len(files)} binary={binary} "
          f"cycles={cycles} queries={queries} timeout={timeout:.0f}s")
    print(f"rss bound: growth at most {max_growth_mib:.0f} MiB")
    clients = []
    try:
        client = Client(binary, timeout, root, files)
        clients.append(client)
        probe = None
        last_empty = None
        for candidate in candidates[:25]:
            try:
                check_all(client, candidate)
            except EmptyAnswer as exc:
                last_empty = exc
                continue
            probe = candidate
            break
        if probe is None:
            print(f"lsp_soak: no candidate answered all four features; "
                  f"last empty: {last_empty}", file=sys.stderr)
            return 2
        caller_path, caller_line, _ = probe["caller"]
        print(f"probe: {probe['name']} def "
              f"{probe['def_path'].relative_to(root)}:{probe['def_line'] + 1} "
              f"caller {caller_path.relative_to(root)}:{caller_line + 1} "
              f"callers={probe['n_callers']}")
        rss_before = rss_mib(client.server.proc.pid)
        latencies = {feature: [] for feature in FEATURES}
        def_path = probe["def_path"]
        for cycle in range(cycles):
            current = client.texts[def_path]
            toggled = current[:-len(MARKER)] if current.endswith(MARKER) \
                else current + MARKER
            client.edit(def_path, toggled)
            for _round in range(queries):
                check_all(client, probe, latencies)
            client.alive()
        rss_after = rss_mib(client.server.proc.pid)
        new_name, n_touched = rename_phase(client, probe, disk_texts)
        print(f"rename: {probe['name']} -> {new_name} across "
              f"{n_touched} files by didChange, then renamed back: ok")
        check_all(client, probe)
        client.close()
        restarted = Client(binary, timeout, root, files)
        clients.append(restarted)
        check_all(restarted, probe)
        print("restart: server restarted, reopened all files, "
              "all four features answered: ok")
        restarted.close()
    except SoakError as exc:
        print(f"soak: FAIL {exc}", file=sys.stderr)
        return 1
    finally:
        for client in clients:
            if client.server.proc.poll() is None:
                client.server.proc.kill()
    failed = False
    if rss_before is None or rss_after is None:
        print("rss: unmeasured (ps gave no value)")
    else:
        growth = rss_after - rss_before
        print(f"rss: before {rss_before:.1f} MiB after {rss_after:.1f} MiB "
              f"growth {growth:.1f} MiB (bound {max_growth_mib:.0f} MiB)")
        if growth > max_growth_mib:
            print(f"soak: FAIL rss growth {growth:.1f} MiB exceeds bound "
                  f"{max_growth_mib:.0f} MiB", file=sys.stderr)
            failed = True
    for feature in FEATURES:
        samples = latencies[feature]
        if samples:
            print(f"{feature}: n={len(samples)} "
                  f"p50 {percentile(samples, 0.5):.2f} ms "
                  f"p95 {percentile(samples, 0.95):.2f} ms "
                  f"max {max(samples):.2f} ms")
    print("soak: FAIL" if failed else "soak: PASS")
    return 1 if failed else 0


FAKE_SERVER = r"""#!/usr/bin/env python3
import json, os, re, sys, time
mode = os.environ.get("SOAK_FAKE_MODE", "ok")
stream_in = sys.stdin.buffer
stream_out = sys.stdout.buffer
refs = 0
retained = []
symbol_by_uri = {}

def send(obj):
    body = json.dumps(obj).encode()
    stream_out.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    stream_out.flush()

while True:
    length = None
    while True:
        line = stream_in.readline()
        if not line:
            sys.exit(0)
        if line.strip() == b"":
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    if length is None:
        continue
    message = json.loads(stream_in.read(length))
    method = message.get("method")
    if method == "exit":
        break
    if "id" not in message:
        if method in ("textDocument/didOpen", "textDocument/didChange"):
            note_params = message.get("params") or {}
            note_doc = note_params.get("textDocument") or {}
            changes = note_params.get("contentChanges") or []
            note_text = note_doc.get("text") or (changes[0].get("text") if changes else "")
            found = re.search(r"def\s+([a-z_][a-z0-9_]*)", note_text or "")
            if found:
                symbol_by_uri[note_doc.get("uri", "")] = found.group(1)
        continue
    params = message.get("params") or {}
    text_doc = params.get("textDocument") or {}
    position = params.get("position") or {"line": 0, "character": 0}
    location = {"uri": text_doc.get("uri", ""), "range": {"start": position, "end": position}}
    if method == "initialize":
        result = {"capabilities": {}}
    elif method == "shutdown":
        result = None
    elif method == "textDocument/references":
        refs += 1
        if mode == "die":
            os._exit(3)
        if mode == "grow":
            retained.append(bytearray(1024 * 1024))
            time.sleep(0.05)
        result = [] if (mode == "empty" and refs > 1) else [location]
    elif method == "textDocument/definition":
        result = location
    elif method == "textDocument/hover":
        result = {"contents": {"kind": "markdown", "value": "go/1"}}
    elif method == "textDocument/documentSymbol":
        result = [{"name": symbol_by_uri.get(text_doc.get("uri", ""), "go"), "kind": 12,
                   "range": {"start": {"line": 0, "character": 0}, "end": {"line": 2, "character": 3}},
                   "selectionRange": {"start": {"line": 1, "character": 6}, "end": {"line": 1, "character": 8}},
                   "children": []}]
    else:
        result = None
    send({"jsonrpc": "2.0", "id": message["id"], "result": result})
    if mode == "hang" and method == "initialize":
        time.sleep(3600)
"""


def _selftest():
    """Pass a well-behaved fake; prove empty answers and a dying server fail.

    The fake sits only at the process boundary: the soak logic, probe
    picking, rename and restart all run for real against its framed JSON.
    """
    import subprocess as sp
    import tempfile

    failures = []
    linear = [{"t_s": float(t), "rss_mib": 100.0 + t} for t in (0, 10, 20)]
    if _rss_slope_mib_per_hour(linear) != 3600.0:
        failures.append("least-squares slope of 1 MiB per 10s is not 3600 MiB/h")
    if _rss_slope_mib_per_hour(linear[:1]) is not None:
        failures.append("slope with one sample is not None")
    flat = [{"t_s": 5.0, "rss_mib": 100.0}, {"t_s": 5.0, "rss_mib": 110.0}]
    if _rss_slope_mib_per_hour(flat) is not None:
        failures.append("slope with zero time spread is not None")
    pressured = _pressure_text("defmodule A do\n", 1)
    if len("defmodule A do\n") + 1024 * 1024 > len(pressured) or not pressured.startswith("defmodule A do\n"):
        failures.append("pressure text does not pad past 1 MiB over the original text")
    sleeper = sp.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
    try:
        sleeper.kill()
        if not _wait_for_exit(sleeper, 5):
            failures.append("killed sleeper did not exit within the wait bound")
    finally:
        if sleeper.poll() is None:
            sleeper.kill()
            sleeper.wait(timeout=5)
    with tempfile.TemporaryDirectory() as tmp:
        base = pathlib.Path(tmp)
        fake = base / "fake_lsp.py"
        fake.write_text(FAKE_SERVER)
        fake.chmod(0o755)
        fixture = base / "proj"
        (fixture / "lib").mkdir(parents=True)
        (fixture / "lib" / "a.ex").write_text(
            "defmodule A do\n  def go(x), do: x\nend\n")
        (fixture / "lib" / "b.ex").write_text(
            "defmodule B do\n  def go2, do: A.go(1)\nend\n")
        (fixture / "lib" / "big.ex").write_text(
            "# soak padding pad pad pad pad pad\n" * 6000)

        def run_fake(mode, timeout="10", extra=()):
            env = dict(os.environ)
            env["SOAK_FAKE_MODE"] = mode
            return sp.run([sys.executable, str(pathlib.Path(__file__).resolve()),
                           str(fixture), "--binary", str(fake),
                           "--cycles", "2", "--queries", "1", "--timeout", timeout,
                           *extra],
                          capture_output=True, text=True, env=env, timeout=120)

        out = run_fake("ok")
        if out.returncode != 0:
            failures.append(f"well-behaved fake exited {out.returncode}: "
                            f"{(out.stderr or out.stdout).strip()[:160]}")
        if "soak: PASS" not in out.stdout or "rss bound" not in out.stdout:
            failures.append("well-behaved fake did not report PASS and the bound")
        out = run_fake("empty")
        if out.returncode != 1:
            failures.append(f"empty-references fake exited {out.returncode}, expected 1")
        out = run_fake("die")
        if out.returncode == 0:
            failures.append("dying fake exited 0, expected a failure")
        started = time.time()
        out = run_fake("hang", timeout="5")
        elapsed = time.time() - started
        if out.returncode != 1:
            failures.append(f"hanging fake exited {out.returncode}, expected 1")
        if elapsed > 20:
            failures.append(f"hanging fake took {elapsed:.0f}s, "
                            f"expected exit within the 5s deadline")
        if "timeout" not in out.stderr or "sending" not in out.stderr:
            failures.append("hanging fake did not fail on the bounded send: "
                            + out.stderr.strip()[:160])
        json_path = base / "soak.json"
        started = time.time()
        out = run_fake("ok", extra=["--clients", "2", "--duration", "3",
                                    "--json", str(json_path)])
        elapsed = time.time() - started
        if out.returncode != 0:
            failures.append(f"multi-client fake exited {out.returncode}: "
                            f"{(out.stderr or out.stdout).strip()[:160]}")
        if "clients=2" not in out.stdout or "client 0:" not in out.stdout \
                or "client 1:" not in out.stdout or "soak: PASS" not in out.stdout:
            failures.append("multi-client fake did not report both clients and PASS")
        if elapsed > 25:
            failures.append(f"multi-client fake took {elapsed:.0f}s, expected near 3s duration bound")
        try:
            data = json.loads(json_path.read_text())
            rows = data["clients"]
            if len(rows) != 2 or data["aggregate"]["crashes"] != 0 \
                    or data["aggregate"]["empty_answers"] != 0 \
                    or sum(r["restarts"] for r in rows) != 2 \
                    or any(0 == r["cycles"] for r in rows):
                failures.append(f"multi-client JSON wrong: {str(data)[:160]}")
        except Exception as exc:
            failures.append(f"multi-client JSON unreadable: {exc}")
        out = run_fake("ok", extra=["--clients", "2", "--duration", "3",
                                    "--sample-seconds", "1",
                                    "--max-rss-mib", "4096",
                                    "--max-leak-mib-per-hour", "100000000",
                                    "--json", str(json_path)])
        if out.returncode != 0:
            failures.append(f"sampled fake exited {out.returncode}: "
                            f"{(out.stderr or out.stdout).strip()[:160]}")
        try:
            sampled = json.loads(json_path.read_text())
            if sampled.get("max_rss_mib") != 4096 \
                    or sampled.get("sample_seconds") != 1 \
                    or any(2 > len(r["rss_samples"]) for r in sampled["clients"]) \
                    or any(r["rss_slope_mib_per_hour"] is None
                           for r in sampled["clients"]):
                failures.append(f"sampled JSON wrong: {str(sampled)[:160]}")
        except Exception as exc:
            failures.append(f"sampled JSON unreadable: {exc}")
        out = run_fake("ok", extra=["--clients", "1", "--duration", "2",
                                    "--sample-seconds", "1",
                                    "--max-rss-mib", "1"])
        if out.returncode != 1 or "rss peak" not in (out.stdout + out.stderr):
            failures.append(f"peak-bound fake exited {out.returncode}, expected 1 "
                            f"naming rss peak: {out.stdout.strip()[:160]}")
        out = run_fake("grow", extra=["--clients", "1", "--duration", "3",
                                      "--sample-seconds", "0.5",
                                      "--max-rss-mib", "100000",
                                      "--max-rss-growth-mib", "100000",
                                      "--max-leak-mib-per-hour", "1000"])
        if out.returncode != 1 or "rss_slope" not in out.stdout:
            failures.append(f"leak-slope fake exited {out.returncode}, expected 1 "
                            f"with rss_slope: {out.stdout.strip()[:160]}")
        out = run_fake("ok", extra=["--duration", "2"])
        if out.returncode != 0 or "clients=2" not in out.stdout:
            failures.append("duration-only fake did not default to 2 clients")
        out = run_fake("empty", extra=["--clients", "2", "--duration", "5"])
        if out.returncode != 1 or "soak: FAIL" not in out.stdout:
            failures.append(f"empty multi-client fake exited {out.returncode}, expected 1/FAIL")
        out = run_fake("ok", extra=["--clients", "2", "--duration", "2",
                                    "--sample-seconds", "1",
                                    "--max-rss-mib", "4096",
                                    "--crash-recovery",
                                    "--memory-pressure-mib", "1",
                                    "--json", str(json_path)])
        if out.returncode != 0:
            failures.append(f"stress fake exited {out.returncode}: "
                            f"{(out.stderr or out.stdout).strip()[:160]}")
        if out.stdout.count("crash_recoveries=1") != 2 or "memory_pressure_mib=1 " not in out.stdout:
            failures.append("stress fake did not report one crash recovery and 1 MiB pressure per client")
        try:
            stressed = json.loads(json_path.read_text())
            if not stressed.get("crash_recovery") \
                    or stressed.get("memory_pressure_mib_per_client") != 1 \
                    or stressed["aggregate"]["crash_recoveries"] != 2 \
                    or any(r["crash_recoveries"] != 1 or r["memory_pressure_mib"] != 1
                           for r in stressed["clients"]):
                failures.append(f"stress JSON wrong: {str(stressed)[:160]}")
        except Exception as exc:
            failures.append(f"stress JSON unreadable: {exc}")

    for failure in failures:
        print(f"selftest: {failure}", file=sys.stderr)
    print(f"selftest: passes a good fake, refuses empty, dying and hanging "
          f"ones, checks 2-client duration bounds and stress recovery/pressure, {len(failures)} failed")
    return 1 if failures else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", nargs="?", help="a project root to open over LSP")
    parser.add_argument("--cycles", type=int, default=20,
                        help="didChange edit cycles (default 20)")
    parser.add_argument("--queries", type=int, default=2,
                        help="query rounds per cycle; each round asks references, "
                             "definition, hover and documentSymbol (default 2)")
    parser.add_argument("--clients", type=int, default=argparse.SUPPRESS,
                        help="independent server/client pairs in duration mode; "
                             "defaults to 2 when --clients or --duration is given, "
                             "and to the original 1-client cycle mode when neither is given")
    parser.add_argument("--duration", type=float, default=argparse.SUPPRESS,
                        help="continuous edit/query seconds per client; defaults to 60 "
                             "when --clients or --duration is given")
    parser.add_argument("--json", default=argparse.SUPPRESS,
                        help="write duration-mode metrics JSON to this path")
    parser.add_argument("--binary", default="target/release/bestowen")
    parser.add_argument("--timeout", type=float, default=30.0,
                        help="per-request timeout in seconds (default 30)")
    parser.add_argument("--max-rss-growth-mib", type=float, default=64.0,
                        help="fail when server RSS grows past this (default 64 MiB)")
    parser.add_argument("--max-rss-mib", type=float, default=argparse.SUPPRESS,
                        help="duration mode: fail when sampled peak server RSS "
                             "passes this MiB bound (no peak bound when omitted)")
    parser.add_argument("--max-leak-mib-per-hour", type=float,
                        default=argparse.SUPPRESS,
                        help="duration mode: fail when the least-squares RSS "
                             "slope passes this MiB/hour bound")
    parser.add_argument("--sample-seconds", type=float, default=argparse.SUPPRESS,
                        help="duration mode: periodic RSS sample interval in "
                             "seconds (default 10)")
    parser.add_argument("--crash-recovery", action="store_true",
                        default=argparse.SUPPRESS,
                        help="duration mode: kill each server after the loop "
                             "and require a fresh server to answer all four features")
    parser.add_argument("--memory-pressure-mib", type=float,
                        default=argparse.SUPPRESS,
                        help="duration mode: per client, hold a padded probe "
                             "definition file of at least this many MiB by didChange, "
                             "require all four features and the RSS bounds under it, "
                             "then restore the exact prior text")
    parser.add_argument("--selftest", action="store_true",
                        help="run the fake-server selftest on a tiny fixture")
    args = parser.parse_args()
    if args.selftest:
        return _selftest()
    if not args.corpus:
        parser.print_usage(sys.stderr)
        return 2
    clients_set = hasattr(args, "clients")
    duration_set = hasattr(args, "duration")
    bounds_set = (hasattr(args, "max_rss_mib")
                  or hasattr(args, "max_leak_mib_per_hour")
                  or hasattr(args, "sample_seconds")
                  or hasattr(args, "crash_recovery")
                  or hasattr(args, "memory_pressure_mib"))
    if clients_set or duration_set or bounds_set:
        clients = args.clients if clients_set else DEFAULT_CLIENTS
        duration = args.duration if duration_set else DEFAULT_DURATION_SECONDS
    else:
        clients = 1
        duration = None
    max_rss_mib = getattr(args, "max_rss_mib", None)
    max_leak = getattr(args, "max_leak_mib_per_hour", None)
    sample_seconds = getattr(args, "sample_seconds", 10.0)
    json_path = getattr(args, "json", None)
    crash_recovery = getattr(args, "crash_recovery", False)
    memory_pressure_mib = getattr(args, "memory_pressure_mib", None)
    if 1 > clients or (duration is not None and 0 >= duration):
        print("lsp_soak: clients and duration must be positive",
              file=sys.stderr)
        return 2
    if not (args.cycles >= 1 and args.queries >= 1 and args.timeout > 0):
        print("lsp_soak: cycles, queries and timeout must be positive",
              file=sys.stderr)
        return 2
    if ((max_rss_mib is not None and 0 >= max_rss_mib)
            or (max_leak is not None and 0 > max_leak)
            or 0 >= sample_seconds
            or (memory_pressure_mib is not None and 0 >= memory_pressure_mib)):
        print("lsp_soak: rss bounds must be positive and leak bound "
              "non-negative", file=sys.stderr)
        return 2
    root = pathlib.Path(args.corpus)
    if not root.is_dir():
        print(f"lsp_soak: no such corpus: {root}", file=sys.stderr)
        return 2
    binary_path = pathlib.Path(args.binary)
    if "/" in args.binary:
        if not binary_path.exists():
            print(f"lsp_soak: no such binary: {args.binary} "
                  f"(run cargo build --release --bin bestowen first)",
                  file=sys.stderr)
            return 2
    elif shutil.which(args.binary) is None:
        print(f"lsp_soak: binary not on PATH: {args.binary}", file=sys.stderr)
        return 2
    return run(root.resolve(), args.binary, args.cycles, args.queries,
               args.timeout, args.max_rss_growth_mib,
               clients=clients, duration=duration, json_path=json_path,
               max_rss_mib=max_rss_mib, max_leak_mib_per_hour=max_leak,
               sample_seconds=sample_seconds,
               crash_recovery=crash_recovery,
               memory_pressure_mib=memory_pressure_mib)


if __name__ == "__main__":
    raise SystemExit(main())
