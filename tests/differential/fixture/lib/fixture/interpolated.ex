defmodule Fixture.Interpolated do
  def banner(value) do
    "value: #{format(value)}"
  end

  def tag(value) do
    "<#{decorate(value)}>"
  end

  def format(value) do
    to_string(value)
  end

  def decorate(value) do
    format(value)
  end
end