src = System.argv() |> hd() |> to_string() |> File.read!()
name_of = fn node ->
  try do
    head = case tuple_size(node) do
      3 -> elem(node, 2)
      4 -> elem(node, 2)
      _ -> nil
    end
    inner =
      head =
        case head do
          [h | _] when is_tuple(h) -> h
          h -> h
        end
      case head do
        {:when, _, [h | _]} -> h
        h -> h
      end
    case inner do
      {nm, _, _} when is_atom(nm) -> Atom.to_string(nm)
      {nm, _, _, _} when is_atom(nm) -> Atom.to_string(nm)
      _ -> "?"
    end
  rescue
    _ -> "?"
  end
end
walk = fn walk, node, in_quote, acc ->
  cond do
    is_atom(node) or is_number(node) or is_binary(node) -> acc
    is_list(node) -> Enum.reduce(node, acc, fn x, a -> walk.(walk, x, in_quote, a) end)
    is_tuple(node) and tuple_size(node) > 0 ->
      kind = elem(node, 0)
      here = kind == :quote or in_quote
      acc = if is_atom(kind) and kind in [:def, :defp, :defmacro, :defmacrop, :defdelegate, :defguard, :defguardp] and not in_quote,
        do: [name_of.(node) | acc], else: acc
      Enum.reduce(0..(tuple_size(node) - 1), acc, fn i, a -> walk.(walk, elem(node, i), here, a) end)
    true -> acc
  end
end
{:ok, ast} = Code.string_to_quoted(src)
walk.(walk, ast, false, []) |> Enum.frequencies() |> Enum.sort() |> Enum.each(fn {k, v} -> IO.puts("#{k}\t#{v}") end)
