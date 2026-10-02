defmodule Fixture.Shapes do
  defmodule Circle do
    defstruct [:radius]
  end

  def surface(%Circle{radius: radius}) do
    3.14159 * radius * radius
  end

  def label(shape) do
    inspect(shape)
  end

  def describe(shape) do
    parts(label(shape), surface(shape))
  end

  def parts(label, surface) do
    "#{label} / #{surface}"
  end
end