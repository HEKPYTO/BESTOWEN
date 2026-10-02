# Deliberately broken. Recovery is the product: these are the shapes
# docs/spec/testing.md lists, so the fuzzer starts from the cases a human
# would have had to invent.
defmodule Seed.Broken do
  def f do
    case x do

  def g(x) do
    y = %Struct{field:

  def h, do: 1
  def i, do: [do: 1, do: 2]

  def j do
    r = ~r/
    s = ~s#{unclosed
    t = """
    u = fn ->
    v = a |> b() |>
    w = alias A.B, as:
    x = "unterminated
    y = ?\
    z = %{a: 1, b:
