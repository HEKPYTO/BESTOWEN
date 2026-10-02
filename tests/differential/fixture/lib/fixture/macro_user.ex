defmodule Fixture.MacroUser do
  import Fixture.MacroKit

  def sum do
    constant_sum()
  end

  def doubled(value) do
    double(value)
  end

  def shouted do
    shout("hello")
  end

  def quoted do
    quote do
      Fixture.Mathy.add(3, 4)
    end
  end
end