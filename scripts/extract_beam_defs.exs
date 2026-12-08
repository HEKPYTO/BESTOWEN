defmodule ExtractBeamDefs do
  @moduledoc """
  Definitions per module, as Elixir's own compiler recorded them.

      mix run --no-compile scripts/extract_beam_defs.exs _build/dev/lib/engine/ebin

  Reads the `Dbgi` chunk and takes the function definitions out of the abstract
  code -- every function the compiler saw, `defp` included. The exports table
  would only show public functions and would make a comparison look better than
  it is.

  Prints one line per definition: `Module<TAB>name/arity`. No dependencies, so
  it runs under `mix run --no-compile` in a project that has not started.

  Nothing leaves the machine: this reads compiled artefacts already on disk.
  """

  def main([dir]) do
    paths =
      dir
      |> Path.expand()
      |> Path.join("*.beam")
      |> Path.wildcard()
      |> Enum.sort()

    {ok, skipped} = Enum.split_with(paths, &emit/1)

    # A beam this script cannot decode must not disappear quietly. A module that
    # silently drops out of the comparison shrinks the shared population, which
    # is the direction that makes a gate look better, so the count is reported
    # on stderr and the compare_compiler checker surfaces it.
    IO.puts(
      :stderr,
      "#{length(ok)} of #{length(paths)} beams decoded" <>
        if(skipped == [], do: "", else: ", #{length(skipped)} SKIPPED")
    )

    for path <- skipped, do: IO.puts(:stderr, "  skipped: #{path}")
  end

  defp emit(path) do
    with {:ok, {mod, [debug_info: {:debug_info_v1, backend, data}]}} <-
           :beam_lib.chunks(String.to_charlist(path), [:debug_info]),
         {:ok, forms} <- backend.debug_info(:erlang_v1, mod, data, []) do
      for {:function, _line, name, arity, _clauses} <- forms,
          is_atom(name) do
        # A public `defmacro` reaches this loop named `MACRO-<name>`, at one more
        # argument than the source writes, because the compiled macro takes the
        # extra environment argument. Left alone it reads as
        # `MACRO-foo/2` against an index that holds `foo/1`, and the comparison
        # reports a definition the compiler has and the index does not -- a miss
        # the source did not make. Stripping it makes a public macro comparable.
        #
        # A `defmacrop` and a `defguardp` are private and leave no form here at
        # all, so the index holds them and this side never sees them.
        case Atom.to_string(name) do
          "MACRO-" <> real ->
            IO.puts("#{mod}\t#{real}/#{arity - 1}")

          plain ->
            IO.puts("#{mod}\t#{plain}/#{arity}")
        end
      end

      true
    else
      _ -> false
    end
  end
end

ExtractBeamDefs.main(System.argv())