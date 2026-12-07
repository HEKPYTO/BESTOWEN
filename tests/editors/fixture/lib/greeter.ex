defmodule Fixture.Greeter do
  @moduledoc "Greets people."

  defstruct [:name, :greeting]

  @doc "Greets a person by name and returns the greeting."
  def greet(person) do
    "Hello, #{person.name}!"
  end

  def shout(person) do
    person
    |> greet()
    |> String.upcase()
  end
end

defmodule Fixture.Greeter.Formal do
  @moduledoc "Formal greetings."

  @doc "Greets a person formally."
  def greet(person) do
    "Good day, #{person.name}."
  end
end
