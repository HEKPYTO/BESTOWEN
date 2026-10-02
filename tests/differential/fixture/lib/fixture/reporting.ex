defmodule Fixture.Reporting do
  alias Fixture.Mathy
  alias Fixture.Shapes

  def combine(a, b) do
    Mathy.add(a, b)
  end

  def shape_label(shape) do
    Shapes.label(shape)
  end

  def shape_surface(shape) do
    Fixture.Shapes.surface(shape)
  end

  def doubled(a, b) do
    Mathy.multiply(a, b)
  end

  def sum_pair(a, b) do
    add_them(a, b)
  end

  def add_them(a, b) do
    a + b
  end
end