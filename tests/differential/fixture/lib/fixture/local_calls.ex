defmodule Fixture.LocalCalls do
  def step(value) do
    value + 1
  end

  def run(value) do
    step(value)
  end

  def run_twice(value) do
    run(run(value))
  end

  def run_all(values) do
    Enum.map(values, fn value -> run(value) end)
  end
end