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
    dir
    |> Path.expand()
    |> Path.join("*.beam")
    |> Path.wildcard()
    |> Enum.sort()
    |> Enum.each(&emit/1)
  end

  defp emit(path) do
    with {:ok, {mod, [debug_info: {:debug_info_v1, backend, data}]}} <-
           :beam_lib.chunks(String.to_charlist(path), [:debug_info]),
         {:ok, forms} <- backend.debug_info(:erlang_v1, mod, data, []) do
      for {:function, _line, name, arity, _clauses} <- forms,
          is_atom(name) do
        IO.puts("#{mod}\t#{name}/#{arity}")
      end
    else
      _ -> :ok
    end
  end
end

ExtractBeamDefs.main(System.argv())