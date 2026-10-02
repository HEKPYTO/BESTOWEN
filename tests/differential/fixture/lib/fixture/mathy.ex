defmodule Fixture.Mathy do
  def add(a, b), do: a + b

  def multiply(a, b), do: a * b

  def total(values) do
    Enum.reduce(values, 0, fn value, acc -> add(acc, value) end)
  end

  def report(a, b) do
    describe(add(a, b), multiply(a, b))
  end

  def describe(sum, product) do
    "#{sum} / #{product}"
  end
end