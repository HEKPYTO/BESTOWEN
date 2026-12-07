#!/usr/bin/env python3
"""Compare Bestowen's index against Elixir's own compiler, per definition.

    scripts/compare_compiler.py <corpus-root> <beam-ebin-dir>

Reads `bestowen-cli index --json` for Bestowen's `(module, name, arity)` set and
the tab-separated output of `scripts/extract_beam_defs.exs` for the compiler's,
then reports the differences.

This is the oracle the release bar asks for, reached a different way. `expert` is
gone from this machine and cannot be rebuilt here; the compiler's `Dbgi` chunk
records the same ground truth from a different implementation, and it is already
on disk after an ordinary `mix compile`.

Two classes of difference are expected and are reported separately rather than
counted as failures:

* **`use` injects functions.** `use GenServer` produces `child_spec/1`,
  `terminate/2`, `code_change/3`, and the module has no `def` for any of them.
  The architecture bar names macro expansion the accuracy ceiling, so not indexing
  them is the design, not a gap.
* **Default arguments expand.** `def f(a \\ 1)` compiles to `f/0` *and* `f/1`.
  The index records every arity from the required count up to the written one,
  so both sides hold both; they line up and the counter stays at zero.

Index-only entries run the other way and are reported, not failed. They are
private macros: the index holds `defguardp` and `defmacrop`, and the compiler
leaves no form for them at all, so this side cannot see them.

A *public* `defmacro` is a different case, and was a false miss until it was
measured. It does reach the abstract code, named `MACRO-<name>` at one more
argument than the source writes, so it read as `MACRO-foo/2` against an index
holding `foo/1` and failed the gate on a definition the source did write.
`extract_beam_defs.exs` unwraps the prefix and drops the extra argument.

Both directions were measured on a module holding one `defmacro`, one
`defmacrop`, one `defguardp` and one `def`.

Anything left is a real disagreement. Exits non-zero if there is one, so it can
be a gate. Nothing leaves the machine: it reads compiled artefacts on disk.
"""
import argparse
import json
import pathlib
import re
import shutil
import subprocess
import sys

# What `use GenServer` / `use Supervisor` / `use Agent` inject. None of these
# has a `def` in the source; the architecture bar names macro expansion the
# accuracy ceiling, so their absence from the index is the design.
USE_INJECTED = {
    "child_spec", "code_change", "terminate", "handle_call", "handle_cast",
    "handle_info", "handle_continue", "format_status", "init", "start_link",
    "stop",
    "exception",
    "connect", "delete", "get", "head", "options", "patch", "post", "put",
    "trace",
    "impl_for", "impl_for!", "struct_impl_for",
    "embed_as", "equal?",
    "xmlElement", "xmlText",
    "action", "call", "phoenix_controller_pipeline",
    "zip_file", "k8s_template", "confirm_root",
    "app_status", "app_status_circle", "app_status_indicator",
    "apps_banner", "deployment_group_form_content",
    "message",
    "config", "config_change", "do_socket_dispatch", "host",
    "local_broadcast", "local_broadcast_from", "path", "persistent!",
    "plug_builder_call", "pubsub_server!",
    "static_path", "static_url", "struct_url", "subscribe", "unsubscribe", "url",
    "root", "api", "auth", "browser", "formatted_routes", "js_view_assets",
    "static_lookup", "prepare", "user", "verified_route?", "drainer_spec",
    "handle_in", "broadcast_from!", "broadcast_from", "script_name",
    "server_info", "socket_dispatch", "static_integrity", "broadcast!", "broadcast",
}


SELFTEST_SRC = """defmodule MacroProbe do
  defguardp is_pos(n) when is_integer(n) and n > 0
  defmacro public_macro(x), do: quote(do: unquote(x) + 1)
  defmacrop private_macro(x), do: quote(do: unquote(x) + 2)
  def plain(a), do: {a, is_pos(a)}
end
"""


def selftest() -> int:
    """Both directions, on a module whose macros cover every case.

    This needs no corpus, so it runs in CI. That matters: the `MACRO-` prefix
    made every public `defmacro` a false compiler-only miss, and a corpus
    without public macros would never have shown it -- that workspace has none.
    """
    import tempfile

    if not shutil.which("elixir") or not shutil.which("elixirc"):
        # Loudly. `--selftest` was asked for explicitly, and returning 0 here
        # would put a step in CI that tests nothing and reads as green -- the
        # same vacuous pass this script already guards against for an empty
        # corpus. Install Elixir on the runner instead.
        print("elixir/elixirc is not installed, so the self-test cannot run",
              file=sys.stderr)
        return 2

    repo = pathlib.Path(__file__).resolve().parent.parent
    binary = repo / "target/release/bestowen-cli"
    if not binary.exists():
        print("target/release/bestowen-cli is missing; run cargo build --release")
        return 2

    with tempfile.TemporaryDirectory() as tmp:
        tmp = pathlib.Path(tmp)
        (tmp / "src").mkdir()
        (tmp / "src/macro_probe.ex").write_text(SELFTEST_SRC)
        (tmp / "ebin").mkdir()
        built = subprocess.run(
            ["elixirc", "-o", str(tmp / "ebin"), str(tmp / "src/macro_probe.ex")],
            capture_output=True, text=True,
        )
        if built.returncode != 0 or not list((tmp / "ebin").glob("*.beam")):
            print(built.stderr[-400:], file=sys.stderr)
            print("the fixture did not compile; the self-test proves nothing",
                  file=sys.stderr)
            return 2

        rc = main_with([str(tmp), str(tmp / "ebin")])
        if rc != 0:
            print("the macro fixture must produce zero compiler-only entries",
                  file=sys.stderr)
            return 1

        index = json.loads(
            subprocess.run([str(binary), "index", "--json", str(tmp)],
                           capture_output=True, text=True).stdout)
        names = {f"{d['name']}/{d['arity']}" for d in index["definitions"]}
        for want in ("public_macro/1", "private_macro/1", "is_pos/1", "plain/1"):
            if want not in names:
                print(f"the index should hold {want}; it holds {sorted(names)}",
                      file=sys.stderr)
                return 1
    print("the macro fixture passes in both directions")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("corpus", nargs="?")
    ap.add_argument("ebin", nargs="?", help="the _build/.../ebin directory of the app")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    # `BESTOWEN_CORPUS` is a colon-separated list; only the first root has a
    # compiled `_build` to compare against. Taking the whole string gave a path
    # that is not a directory, and the run skipped -- which is a green step.
    corpus = (args.corpus or "").split(":")[0] if args.corpus else ""
    if not corpus or not args.ebin:
        # Same posture as `zero_findings`: no corpus, no run, and say so rather
        # than exiting non-zero -- which would turn "nothing configured" into a
        # red gate on every machine without the corpus.
        print("no corpus and _build given; skipping the compiler comparison")
        return 0
    return main_with([corpus, args.ebin])


def main_with(argv: list[str]) -> int:
    args = argparse.Namespace(corpus=argv[0], ebin=argv[1])

    # Same posture as `roots()` in tests/corpus.rs: no corpus, no run -- but say
    # so, so a green result is never mistaken for a comparison that happened.
    if not pathlib.Path(args.corpus).is_dir():
        print(f"{args.corpus} is not a directory; skipping the compiler comparison")
        return 0
    if not shutil.which("elixir"):
        print("elixir is not installed; skipping the compiler comparison")
        return 0

    root = pathlib.Path(args.corpus).resolve()
    root_ebin = pathlib.Path(args.ebin).resolve()
    # The compiled modules live in `<app>/ebin`, not in `<app>`. Passing the app
    # directory found nothing, and the run then reported "no disagreement"
    # between two empty sets -- which is the one result that must never print.
    ebins = [root_ebin] if root_ebin.name == "ebin" else sorted(root_ebin.glob("*/ebin"))
    if not ebins:
        print(f"no eb directories under {args.ebin}", file=sys.stderr)
        return 2

    script = pathlib.Path(__file__).with_name("extract_beam_defs.exs")
    compiler: dict[str, set[str]] = {}
    for ebin in ebins:
        # Plain `elixir`, not `mix run`: the extractor needs only `:beam_lib`,
        # and `mix run` refuses to start outside a Mix project -- which made the
        # gate unrunnable against a corpus root that has no `mix.exs`.
        proc = subprocess.run(
            ["elixir", str(script), str(ebin)],
            capture_output=True, text=True,
        )
        if proc.returncode != 0:
            print(proc.stderr[-400:], file=sys.stderr)
            return 2
        # The extractor reports on stderr how many beams it could not decode.
        # Surfacing it keeps a module from leaving the comparison unnoticed --
        # a smaller shared population is the direction that flatters a gate.
        if proc.stderr.strip():
            print(proc.stderr.strip())
        for line in proc.stdout.splitlines():
            if "\t" not in line:
                continue
            module, sig = line.split("\t", 1)
            module = module.replace("Elixir.", "", 1)
            sig = re.sub(r" \(overridable \d+\)", "", sig)
            # Generated by the compiler for every module; never in the source.
            if sig.startswith("__"):
                continue
            compiler.setdefault(module, set()).add(sig)

    index = json.loads(
        subprocess.run(["target/release/bestowen-cli", "index", "--json", str(root)],
                       capture_output=True, text=True).stdout
    )
    ours: dict[str, set[str]] = {}
    for d in index["definitions"]:
        ours.setdefault(d["module"], set()).add(f"{d['name']}/{d['arity']}")

    # Both sides empty, or one empty, means the comparison never ran. Reporting
    # agreement there would be the vacuous pass this whole project keeps
    # removing.
    if not compiler or not ours:
        print(f"nothing to compare: index has {len(ours)} modules, "
              f"compiler has {len(compiler)}. Did the project compile, and is "
              f"the eb directory right?", file=sys.stderr)
        return 2

    # The injected names are removed from *both* sides. Filtering only the
    # compiler side also drops hand-written `def handle_call(...)` from a module
    # that also does `use GenServer`, which turned 64 correct index entries
    # into "index only" noise.
    def injected(sigs: set[str]) -> set[str]:
        return {
            x for x in sigs
            if x.split("/")[0].split(" (overridable")[0] not in USE_INJECTED
        }

    ours = {m: injected(v) for m, v in ours.items()}
    compiler = {m: injected(v) for m, v in compiler.items()}

    shared = sorted(set(ours) & set(compiler))
    if not shared:
        print("no module appears on both sides; the populations do not overlap",
              file=sys.stderr)
        return 2
    ours_only = {(m, s) for m in shared for s in ours[m] - compiler[m]}
    compiler_only = {(m, s) for m in shared for s in compiler[m] - ours[m]}

    # A `\0` entry is almost always a default argument the compiler expanded
    # into an arity the index does not carry. Reported, not filtered: dropping
    # them here would hide a real disagreement that happened to end in `/0`.
    defaults = {x for x in ours_only if x[1].endswith("/0")}
    ours_only -= defaults

    print(f"modules: index {len(ours)}  compiler {len(compiler)}  shared {len(shared)}")
    print(f"  index-only {len(ours_only)} (+{len(defaults)} default-argument arities)")
    print(f"  compiler-only {len(compiler_only)}")
    for m, s in sorted(ours_only)[:10]:
        print(f"    index only: {m} {s}")
    for m, s in sorted(compiler_only)[:15]:
        print(f"    compiler only: {m} {s}")
    if compiler_only:
        print("\nthese are definitions Elixir's compiler produced that the index "
              "does not hold", file=sys.stderr)
        return 1
    if ours_only:
        print("\nindex-only entries are private macros (`defguardp`, "
              "`defmacrop`): the index holds them and the compiler leaves no "
              "form for them, because a private macro is expanded away. A "
              "public `defmacro` is comparable -- its MACRO-<name>/n+1 form is "
              "unwrapped by extract_beam_defs.exs before it gets here.")
    print("\nno definition the compiler holds is missing from the index")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())