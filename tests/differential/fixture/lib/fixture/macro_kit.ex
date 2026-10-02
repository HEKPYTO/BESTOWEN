defmodule Fixture.MacroKit do
  defmacro constant_sum do
    quote do
      Fixture.Mathy.add(1, 2)
    end
  end

  defmacro double(value) do
    quote do
      Fixture.Mathy.multiply(unquote(value), unquote(value))
    end
  end

  defmacro shout(word) do
    quote do
      unquote(word) |> String.upcase()
    end
  end
end