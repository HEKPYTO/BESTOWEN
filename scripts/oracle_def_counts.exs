defmodule OracleDefCounts do
  @def_kinds [:def, :defp, :defmacro, :defmacrop, :defdelegate, :defguard, :defguardp]
  @skipped_dirs ["_build", "deps", "node_modules"]
  @accepted ["ambiguous"]
  @max_symlink_hops 40

  def main(argv) do
    root = parse_args(argv)
    oracle = scan_oracle(root)

    if oracle.file_count == 0 do
      fail("no Elixir source files under #{root}", 1)
    end

    cli = resolve_cli()
    bestowen = run_bestowen(cli, root)
    differences = build_differences(oracle, bestowen)
    emit(differences)

    unexplained =
      Enum.count(differences, fn row -> row.classification not in @accepted end)

    accepted = length(differences) - unexplained

    IO.puts(
      :stderr,
      "oracle_def_counts: #{oracle.file_count} files, #{map_size(oracle.modules)} modules, " <>
        "#{oracle.definition_count} definitions; #{length(differences)} differences " <>
        "(#{accepted} accepted, #{unexplained} unexplained)"
    )

    if unexplained > 0, do: System.halt(1)
  end

  defp parse_args([arg]) do
    root = Path.expand(arg)

    if File.dir?(root) do
      root
    else
      fail("#{arg} is not a directory")
    end
  end

  defp parse_args(_args) do
    fail("usage: elixir scripts/oracle_def_counts.exs <corpus-root>")
  end

  defp fail(message, code \\ 2) do
    IO.puts(:stderr, "oracle_def_counts: #{message}")
    System.halt(code)
  end

  defp resolve_cli do
    env = System.get_env("BESTOWEN_CLI")

    resolved =
      cond do
        is_binary(env) and env != "" ->
          if File.exists?(env), do: Path.expand(env), else: System.find_executable(env) || env

        true ->
          System.find_executable("bestowen-cli")
      end

    case resolved do
      nil ->
        fail("bestowen-cli not found; set BESTOWEN_CLI or put bestowen-cli on PATH")

      path ->
        path
    end
  end

  defp walk_files(root) do
    canonical_root =
      case canonical_path(root) do
        {:ok, path} -> path
        {:error, reason} -> fail("cannot resolve #{root}: #{inspect(reason)}")
      end

    walk_dir(
      root,
      canonical_root,
      canonical_root,
      root,
      MapSet.new([canonical_root]),
      []
    )
    |> elem(1)
  end

  defp walk_dir(dir, canonical_dir, canonical_root, caller_root, seen, acc) do
    case File.ls(dir) do
      {:ok, entries} ->
        Enum.reduce(entries, {seen, acc}, fn name, {seen, acc} ->
          if String.starts_with?(name, ".") or name in @skipped_dirs do
            {seen, acc}
          else
            path = Path.join(dir, name)

            case File.lstat(path) do
              {:ok, stat} ->
                walk_entry(
                  path,
                  name,
                  stat,
                  canonical_dir,
                  canonical_root,
                  caller_root,
                  seen,
                  acc
                )

              {:error, _reason} ->
                {seen, acc}
            end
          end
        end)

      {:error, reason} ->
        fail("cannot list #{dir}: #{:file.format_error(reason)}")
    end
  end

  defp walk_entry(path, name, stat, canonical_dir, canonical_root, caller_root, seen, acc) do
    if stat.type == :symlink do
      case canonical_path(path) do
        {:ok, target} ->
          is_dir =
            case File.stat(target) do
              {:ok, %File.Stat{type: :directory}} -> true
              _ -> false
            end

          track_entry(target, path, true, is_dir, canonical_root, caller_root, seen, acc)

        {:error, _reason} ->
          {seen, acc}
      end
    else
      target = Path.join(canonical_dir, name)

      track_entry(
        target,
        path,
        false,
        stat.type == :directory,
        canonical_root,
        caller_root,
        seen,
        acc
      )
    end
  end

  defp track_entry(target, path, is_link, is_dir, canonical_root, caller_root, seen, acc) do
    relative = relative_to_root(target, canonical_root)

    cond do
      is_nil(relative) ->
        {seen, acc}

      is_dir ->
        if MapSet.member?(seen, target) do
          {seen, acc}
        else
          reported = if is_link, do: Path.join(caller_root, relative), else: path

          walk_dir(
            reported,
            target,
            canonical_root,
            caller_root,
            MapSet.put(seen, target),
            acc
          )
        end

      MapSet.member?(seen, target) ->
        {seen, acc}

      true ->
        seen = MapSet.put(seen, target)
        reported = if is_link, do: Path.join(caller_root, relative), else: path

        if Path.extname(reported) in [".ex", ".exs"] do
          {seen, [Path.expand(reported) | acc]}
        else
          {seen, acc}
        end
    end
  end

  defp relative_to_root(target, root) do
    target_parts = Path.split(target)
    root_parts = Path.split(root)

    if Enum.take(target_parts, length(root_parts)) == root_parts do
      case Enum.drop(target_parts, length(root_parts)) do
        [] -> "."
        parts -> Path.join(parts)
      end
    end
  end

  defp canonical_path(path) do
    absolute =
      case Path.type(path) do
        :relative -> Path.join(File.cwd!(), path)
        _ -> path
      end

    [root | parts] = Path.split(absolute)
    resolve_path(parts, [root], 0)
  end

  defp resolve_path([], base, _hops), do: {:ok, Path.join(base)}

  defp resolve_path(["." | rest], base, hops) do
    resolve_path(rest, base, hops)
  end

  defp resolve_path([".." | rest], base, hops) do
    base =
      if length(base) > 1 do
        Enum.drop(base, -1)
      else
        base
      end

    resolve_path(rest, base, hops)
  end

  defp resolve_path([name | rest], base, hops) do
    next_base = base ++ [name]

    case File.lstat(Path.join(next_base)) do
      {:ok, %File.Stat{type: :symlink}} ->
        if hops >= @max_symlink_hops do
          {:error, :eloop}
        else
          case File.read_link(Path.join(next_base)) do
            {:ok, target} ->
              {next_base, next_parts} = splice_target(target, base, rest)
              resolve_path(next_parts, next_base, hops + 1)

            {:error, reason} ->
              {:error, reason}
          end
        end

      {:ok, %File.Stat{}} ->
        resolve_path(rest, next_base, hops)

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp splice_target(target, base, rest) do
    case Path.type(target) do
      :relative ->
        {base, Path.split(target) ++ rest}

      _ ->
        [root | parts] = Path.split(target)
        {[root], parts ++ rest}
    end
  end

  defp scan_oracle(root) do
    files = walk_files(root) |> Enum.uniq() |> Enum.sort()

    initial = %{
      modules: %{},
      ambiguous: [],
      unparsed: [],
      errored_files: MapSet.new(),
      file_count: length(files)
    }

    result =
      Enum.reduce(files, initial, fn file, overall ->
        source =
          case File.read(file) do
            {:ok, text} -> text
            {:error, reason} -> fail("cannot read #{file}: #{:file.format_error(reason)}")
          end

        case Code.string_to_quoted(source, file: file, columns: true) do
          {:ok, ast} ->
            acc =
              walk(ast, %{file: file, module: nil}, %{
                defs: %{},
                modules: MapSet.new(),
                ambiguous: []
              })

            modules = file_modules(file, acc)

            %{
              overall
              | modules: merge_modules(overall.modules, modules),
                ambiguous: overall.ambiguous ++ acc.ambiguous
            }

          {:error, reason} ->
            row = row("unparsed", file, "-", "-", "-", "-", format_parse_error(reason))

            %{
              overall
              | unparsed: overall.unparsed ++ [row],
                errored_files: MapSet.put(overall.errored_files, file)
            }
        end
      end)

    definition_count =
      Enum.reduce(result.modules, 0, fn {_module, info}, total ->
        Enum.reduce(info.defs, total, fn {_name, arities}, sum ->
          sum + MapSet.size(arities)
        end)
      end)

    Map.put(result, :definition_count, definition_count)
  end

  defp file_modules(file, acc) do
    all_modules = MapSet.union(acc.modules, MapSet.new(Map.keys(acc.defs)))
    files = MapSet.new([file])

    Enum.reduce(all_modules, %{}, fn module, out ->
      Map.put(out, module, %{files: files, defs: Map.get(acc.defs, module, %{})})
    end)
  end

  defp merge_modules(left, right) do
    Map.merge(left, right, fn _module, a, b ->
      defs =
        Map.merge(a.defs, b.defs, fn _name, x, y -> MapSet.union(x, y) end)

      %{files: MapSet.union(a.files, b.files), defs: defs}
    end)
  end

  defp walk(list, ctx, acc) when is_list(list) do
    Enum.reduce(list, acc, fn node, a -> walk(node, ctx, a) end)
  end

  defp walk({tag, _meta, args}, ctx, acc) when is_atom(tag) and is_list(args) do
    cond do
      tag in [:defmodule, :defprotocol, :defimpl] ->
        walk_module(tag, args, ctx, acc)

      tag in @def_kinds ->
        walk_def(tag, args, ctx, acc)

      tag == :quote and quote_block?(args) ->
        acc

      true ->
        walk(args, ctx, acc)
    end
  end

  defp walk({tag, _meta, _args}, _ctx, acc) when is_atom(tag), do: acc

  defp walk({left, right}, ctx, acc) do
    walk(right, ctx, walk(left, ctx, acc))
  end

  defp walk(tuple, ctx, acc) when is_tuple(tuple) do
    tuple |> Tuple.to_list() |> walk(ctx, acc)
  end

  defp walk(_other, _ctx, acc), do: acc

  defp quote_block?(args) do
    Enum.any?(args, fn
      kw when is_list(kw) -> Keyword.keyword?(kw) and Keyword.has_key?(kw, :do)
      _ -> false
    end)
  end

  defp walk_module(tag, args, ctx, acc) do
    {name_result, opts} = module_name(tag, args, ctx)

    case name_result do
      {:ok, module} ->
        acc = %{acc | modules: MapSet.put(acc.modules, module)}

        case Keyword.get(opts, :do) do
          nil -> acc
          body -> walk(body, %{ctx | module: module}, acc)
        end

      {:dynamic, detail} ->
        row = row("ambiguous", ctx.file, ctx.module || "-", "-", "-", "-", detail)
        %{acc | ambiguous: acc.ambiguous ++ [row]}
    end
  end

  defp module_name(:defimpl, [protocol_ast | rest], ctx) do
    opts = keyword_opts(rest)
    target_ast = Keyword.get(opts, :for)

    result =
      with {:ok, protocol} <- static_ref_name(protocol_ast, ctx),
           {:ok, target} <- static_ref_name(target_ast, ctx) do
        {:ok, "#{protocol}.#{target}"}
      else
        {:error, detail} -> {:dynamic, "defimpl: " <> detail}
      end

    {result, opts}
  end

  defp module_name(_tag, [name_ast | rest], ctx) do
    opts = keyword_opts(rest)

    result =
      case static_module_name(name_ast, ctx) do
        {:ok, name} -> {:ok, name}
        {:error, detail} -> {:dynamic, "module name: " <> detail}
      end

    {result, opts}
  end

  defp module_name(tag, _args, _ctx) do
    {{:dynamic, "malformed #{tag} arguments"}, []}
  end

  defp keyword_opts(rest) do
    Enum.reduce(rest, [], fn
      arg, acc when is_list(arg) ->
        if Keyword.keyword?(arg), do: Keyword.merge(acc, arg), else: acc

      _arg, acc ->
        acc
    end)
  end

  defp static_module_name({:__aliases__, _, [{:__MODULE__, _, _} | rest]}, ctx) do
    with parent when is_binary(parent) <- ctx.module,
         {:ok, tail} <- collect_segments(rest) do
      {:ok, Enum.join([parent | tail], ".")}
    else
      _ -> {:error, "__MODULE__ used with no enclosing module"}
    end
  end

  defp static_module_name({:__aliases__, _, segments}, ctx) do
    with {:ok, parts} <- collect_segments(segments) do
      {:ok, qualify(Enum.join(parts, "."), ctx)}
    end
  end

  defp static_module_name({:__MODULE__, _, _}, ctx) do
    if is_binary(ctx.module) do
      {:ok, ctx.module}
    else
      {:error, "__MODULE__ used with no enclosing module"}
    end
  end

  defp static_module_name(atom, _ctx) when is_atom(atom) and not is_nil(atom) do
    {:ok, atom_module_name(atom)}
  end

  defp static_module_name(other, _ctx) do
    {:error, "unsupported module expression #{inspect(other, limit: 5)}"}
  end

  defp static_ref_name({:__aliases__, _, [{:__MODULE__, _, _} | rest]}, ctx) do
    with parent when is_binary(parent) <- ctx.module,
         {:ok, tail} <- collect_segments(rest) do
      {:ok, Enum.join([parent | tail], ".")}
    else
      _ -> {:error, "__MODULE__ used with no enclosing module"}
    end
  end

  defp static_ref_name({:__aliases__, _, segments}, _ctx) do
    with {:ok, parts} <- collect_segments(segments) do
      {:ok, Enum.join(parts, ".")}
    end
  end

  defp static_ref_name({:__MODULE__, _, _}, ctx) do
    if is_binary(ctx.module) do
      {:ok, ctx.module}
    else
      {:error, "__MODULE__ used with no enclosing module"}
    end
  end

  defp static_ref_name(atom, _ctx) when is_atom(atom) and not is_nil(atom) do
    {:ok, atom_module_name(atom)}
  end

  defp static_ref_name(nil, _ctx), do: {:error, "missing target"}

  defp static_ref_name(other, _ctx) do
    {:error, "unsupported module expression #{inspect(other, limit: 5)}"}
  end

  defp collect_segments(segments) when is_list(segments) do
    Enum.reduce_while(segments, {:ok, []}, fn
      segment, {:ok, acc} when is_atom(segment) ->
        {:cont, {:ok, acc ++ [Atom.to_string(segment)]}}

      {:unquote, _, _}, _acc ->
        {:halt, {:error, "dynamic unquote in module name"}}

      other, _acc ->
        {:halt, {:error, "unsupported module segment #{inspect(other, limit: 5)}"}}
    end)
  end

  defp collect_segments(other) do
    {:error, "unsupported module name #{inspect(other, limit: 5)}"}
  end

  defp atom_module_name(atom) do
    case Atom.to_string(atom) do
      "Elixir." <> rest -> rest
      other -> other
    end
  end

  defp qualify(own, %{module: nil}), do: own
  defp qualify(own, %{module: parent}), do: parent <> "." <> own

  defp walk_def(_kind, [], _ctx, acc), do: acc

  defp walk_def(_kind, [head | _rest] = args, ctx, acc) do
    acc =
      case ctx.module do
        nil ->
          acc

        module ->
          case def_signature(head) do
            {:ok, name, arities} ->
              put_defs(acc, module, name, arities)

            {:dynamic, detail} ->
              row = row("ambiguous", ctx.file, module, "-", "-", "-", detail)
              %{acc | ambiguous: acc.ambiguous ++ [row]}

            :ignore ->
              acc
          end
      end

    walk(args, ctx, acc)
  end

  defp put_defs(acc, module, name, arities) do
    current =
      acc.defs
      |> Map.get(module, %{})
      |> Map.update(name, MapSet.new(arities), &MapSet.union(&1, MapSet.new(arities)))

    %{acc | defs: Map.put(acc.defs, module, current)}
  end

  defp def_signature({:when, _, [inner, _guard]}), do: def_signature(inner)
  defp def_signature({:@, _, [_inner]}), do: {:ok, "@", [1]}

  defp def_signature({{:unquote, _, _}, _meta, _args}) do
    {:dynamic, "dynamic definition name via unquote"}
  end

  defp def_signature({{_dot, _, _}, _meta, _args}) do
    {:dynamic, "dynamic definition head"}
  end

  defp def_signature({name, _meta, args})
       when is_atom(name) and (is_list(args) or is_nil(args)) do
    if name == :unquote do
      {:dynamic, "dynamic definition name via unquote"}
    else
      case arity_range(args) do
        [] -> :ignore
        arities -> {:ok, Atom.to_string(name), arities}
      end
    end
  end

  defp def_signature({name, _meta, _args}) when is_tuple(name) do
    {:dynamic, "dynamic definition name"}
  end

  defp def_signature(other) do
    {:dynamic, "unsupported definition head #{inspect(other, limit: 5)}"}
  end

  defp arity_range(nil), do: [0]

  defp arity_range(args) when is_list(args) do
    written = length(args)

    defaults =
      Enum.count(args, fn
        {:\\, _, [_, _]} -> true
        _ -> false
      end)

    Enum.to_list((written - defaults)..written)
  end

  defp arity_range(_args), do: []

  defp run_bestowen(cli, root) do
    unless Code.ensure_loaded?(JSON) do
      fail("Elixir JSON module is required to decode bestowen-cli --json output")
    end

    {output, status} =
      try do
        System.cmd(cli, ["index", root, "--json"])
      rescue
        error -> fail("cannot run #{cli}: #{Exception.message(error)}")
      end

    if status != 0 do
      fail("#{cli} index exited #{status}: #{String.trim(output)}")
    end

    data =
      case JSON.decode(output) do
        {:ok, value} when is_map(value) ->
          value

        {:ok, _value} ->
          fail("#{cli} index returned non-object JSON")

        {:error, reason} ->
          fail("#{cli} index returned invalid JSON: #{inspect(reason)}")
      end

    case Map.get(data, "files") do
      files when is_integer(files) and files > 0 ->
        parse_bestowen(data)

      files ->
        fail("#{cli} index reported #{inspect(files)} files; expected at least one", 1)
    end
  end

  defp parse_bestowen(data) do
    table = list_field(data, "table")
    definitions = list_field(data, "definitions")
    parse_errors = list_field(data, "parse_errors")
    refused = list_field(data, "refused")

    files_by_module =
      Enum.reduce(table, %{}, fn entry, acc ->
        with %{"file" => file, "name" => name}
             when is_binary(file) and is_binary(name) <- entry do
          file = Path.expand(file)
          Map.update(acc, name, MapSet.new([file]), &MapSet.put(&1, file))
        else
          _ -> acc
        end
      end)

    defs_by_module =
      Enum.reduce(definitions, %{}, fn
        %{"module" => module, "name" => name, "arity" => arity}, acc
        when is_binary(module) and is_binary(name) and is_integer(arity) ->
          module_defs = Map.get(acc, module, %{})
          name_arities = Map.update(module_defs, name, MapSet.new([arity]), &MapSet.put(&1, arity))
          Map.put(acc, module, name_arities)

        other, _acc ->
          fail("bestowen-cli returned malformed definition: #{inspect(other, limit: 5)}")
      end)

    modules =
      (Map.keys(files_by_module) ++ Map.keys(defs_by_module))
      |> Enum.uniq()
      |> Enum.reduce(%{}, fn module, acc ->
        Map.put(acc, module, %{
          files: Map.get(files_by_module, module, MapSet.new()),
          defs: Map.get(defs_by_module, module, %{})
        })
      end)

    parse_error_rows =
      Enum.map(parse_errors, fn entry ->
        file = entry["file"] |> to_string() |> Path.expand()
        line = entry["line"] || "?"
        column = entry["column"] || "?"
        message = entry["message"] || "parse error"

        row(
          "unparsed",
          file,
          "-",
          "-",
          "-",
          "-",
          "bestowen-cli parse error #{line}:#{column}: #{message}"
        )
      end)

    refused_rows =
      Enum.map(refused, fn entry ->
        link = entry["link"] |> to_string() |> Path.expand()
        reason = entry["reason"] || "refused"

        row("unparsed", link, "-", "-", "-", "-", "bestowen-cli refused file: #{reason}")
      end)

    errored_files =
      Enum.reduce(parse_error_rows ++ refused_rows, MapSet.new(), fn row, set ->
        MapSet.put(set, row.file)
      end)

    %{
      modules: modules,
      parse_error_rows: parse_error_rows,
      refused_rows: refused_rows,
      errored_files: errored_files
    }
  end

  defp list_field(data, key) do
    case Map.get(data, key, []) do
      list when is_list(list) ->
        list

      other ->
        fail("bestowen-cli JSON field #{key} is not a list: #{inspect(other, limit: 5)}")
    end
  end

  defp build_differences(oracle, bestowen) do
    skipped = MapSet.union(oracle.errored_files, bestowen.errored_files)
    oracle_modules = drop_skipped(oracle.modules, skipped)
    bestowen_modules = drop_skipped(bestowen.modules, skipped)

    modules =
      (Map.keys(oracle_modules) ++ Map.keys(bestowen_modules))
      |> Enum.uniq()
      |> Enum.sort()

    compare_rows =
      Enum.flat_map(modules, fn module ->
        compare_module(module, Map.get(oracle_modules, module), Map.get(bestowen_modules, module))
      end)

    rows =
      oracle.ambiguous ++
        oracle.unparsed ++
        bestowen.parse_error_rows ++
        bestowen.refused_rows ++
        compare_rows

    Enum.sort_by(rows, fn row ->
      {
        row.classification,
        row.file,
        row.module,
        row.name,
        row.oracle_arity,
        row.bestowen_arity,
        row.detail
      }
    end)
  end

  defp drop_skipped(modules, skipped) do
    Map.reject(modules, fn {_module, info} ->
      MapSet.size(info.files) > 0 and MapSet.subset?(info.files, skipped)
    end)
  end

  defp compare_module(module, oracle_info, bestowen_info) do
    oracle_info = oracle_info || %{files: MapSet.new(), defs: %{}}
    bestowen_info = bestowen_info || %{files: MapSet.new(), defs: %{}}

    if oracle_info.defs == bestowen_info.defs do
      []
    else
      files =
        MapSet.union(oracle_info.files, bestowen_info.files)
        |> MapSet.to_list()
        |> Enum.sort()

      file =
        case files do
          [] -> "-"
          _ -> Enum.join(files, ",")
        end

      normal_diffs(module, file, oracle_info.defs, bestowen_info.defs)
    end
  end

  defp normal_diffs(module, file, oracle_defs, bestowen_defs) do
    names =
      (Map.keys(oracle_defs) ++ Map.keys(bestowen_defs))
      |> Enum.uniq()
      |> Enum.sort()

    Enum.flat_map(names, fn name ->
      oracle_arities = Map.get(oracle_defs, name, MapSet.new())
      bestowen_arities = Map.get(bestowen_defs, name, MapSet.new())

      cond do
        oracle_arities == bestowen_arities ->
          []

        MapSet.size(oracle_arities) > 0 and MapSet.size(bestowen_arities) > 0 ->
          [
            row(
              "arity",
              file,
              module,
              name,
              join_arities(oracle_arities),
              join_arities(bestowen_arities),
              "arity sets differ: oracle #{join_arities(oracle_arities)} vs bestowen #{join_arities(bestowen_arities)}"
            )
          ]

        MapSet.size(oracle_arities) > 0 ->
          Enum.map(Enum.sort(oracle_arities), fn arity ->
            row(
              "missing",
              file,
              module,
              name,
              Integer.to_string(arity),
              "-",
              "definition present in oracle but missing from bestowen index"
            )
          end)

        true ->
          Enum.map(Enum.sort(bestowen_arities), fn arity ->
            row(
              "extra",
              file,
              module,
              name,
              "-",
              Integer.to_string(arity),
              "definition present in bestowen index but not in oracle"
            )
          end)
      end
    end)
  end

  defp join_arities(arities) do
    arities
    |> Enum.sort()
    |> Enum.map_join(",", &Integer.to_string/1)
  end

  defp format_parse_error({meta, message, token}) do
    line = Keyword.get(meta, :line, "?")
    column = Keyword.get(meta, :column, "?")
    text = to_string(message)

    token_text =
      cond do
        is_binary(token) -> token
        is_list(token) -> List.to_string(token)
        true -> inspect(token)
      end

    "Elixir parse error at #{line}:#{column}: #{text}#{token_text}"
  end

  defp format_parse_error(other) do
    "Elixir parse error: #{inspect(other)}"
  end

  defp row(classification, file, module, name, oracle_arity, bestowen_arity, detail) do
    %{
      classification: classification,
      file: cell(file),
      module: cell(module),
      name: cell(name),
      oracle_arity: cell(oracle_arity),
      bestowen_arity: cell(bestowen_arity),
      detail: cell(detail)
    }
  end

  defp cell(value) do
    value
    |> to_string()
    |> String.replace("\t", "\\t")
    |> String.replace("\r", "\\r")
    |> String.replace("\n", "\\n")
  end

  defp emit(rows) do
    Enum.each(rows, fn row ->
      IO.puts(
        Enum.join(
          [
            row.classification,
            row.file,
            row.module,
            row.name,
            row.oracle_arity,
            row.bestowen_arity,
            row.detail
          ],
          "\t"
        )
      )
    end)
  end
end

OracleDefCounts.main(System.argv())
