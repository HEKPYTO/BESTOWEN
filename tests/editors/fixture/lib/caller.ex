defmodule Fixture.Caller do
  @moduledoc "Calls the greeter."

  alias Fixture.Greeter

  def welcome(name) do
    person = %Greeter{name: name, greeting: "hi"}
    Greeter.greet(person)
  end

  def again(name) do
    welcome(name)
  end
end
