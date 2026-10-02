defmodule Fixture.Aliasing do
  alias Fixture.Mathy
  alias Fixture.Shapes, as: S

  def via_full_alias(a, b) do
    Mathy.add(a, b)
  end

  def via_short_alias(shape) do
    S.surface(shape)
  end

  def via_qualified(shape) do
    Fixture.Shapes.label(shape)
  end
end