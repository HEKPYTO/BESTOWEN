literal = 0b1010
octal = 0o755
hex = 0xDEAD_BEEF
float = 1_000.5e-3
char = ?\n
esc = "tab\there \"quoted\" é \x41"
charlist = ~c"not a string"
regexp = ~r/^a(?<x>b+)c$/
upper = ~U"2026-10-02 03:37:00Z"
heredoc = """
line one
  indented #{1 + 1}
trailing
"""

sigil_upper = ~U"""
heredoc sigil, no interpolation
"""

sigil_interp = ~s#{unclosed + 1}
no_interp = ~s(no interpolation #{here})
mods = ~D[2026-10-02]
atom = :some_atom
module = __MODULE__
range = 1..10
step = 1..10//2
bool = true and false or not true
ternary = if(bool, do: :yes, else: :no)
kw = [do: 1, else: 2, do: 3]
struct = %URI{scheme: "https", host: "example.com", port: 443}
map = %{a: 1, "b" => 2, <<c>> => 3}
tuple = {1, :two, "three", [4]}
list = [1, 2 | [3, 4]]
bin = <<1::8, 2::16, "abc"::binary>>
access = %{a: %{b: [1, 2]}} |> Map.get(:a) |> Map.get(:b)
pipe = 1 |> then(&(&1 + 1)) |> tap(&IO.inspect/1) |> then(fn x -> x end)
capture = &Enum.map(&1, fn %{a: a} -> a end)
operator = 2 ** 3 * 4 - 5 / 6 + 7
arrow = fn
  ^pinned ->
    p = %Operator{name: "x"}
    p.name
  %Operator{} = other ->
    other.name

  _ ->
    nil
end

try do
  raise ArgumentError, "boom"
rescue
  e in [ArgumentError, RuntimeError] -> reraise e, __STACKTRACE__
  _ -> :ignored
catch
  :throw, value -> value
after
  :ok
end
