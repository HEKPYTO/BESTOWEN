defmodule Seed.Fixture do
  @moduledoc "A seed for the parser fuzzer. Not a test; input, not expectation."

  use GenServer
  alias Seed.Fixture.{Helper, Repo}
  import Enum, only: [map: 2]
  require Logger

  @default_timeout 5_000
  @roles [:admin, :operator, :viewer]

  defstruct id: nil, role: :viewer, tags: [], meta: %{}

  @type t :: %__MODULE__{id: pos_integer() | nil, role: atom(), tags: [String.t()]}

  @spec start_link(keyword()) :: GenServer.on_start()
  def start_link(opts \\ []) do
    name = Keyword.get(opts, :name, __MODULE__)
    GenServer.start_link(__MODULE__, opts, name: name)
  end

  @impl true
  def init(opts) do
    state = %{
      count: Keyword.get(opts, :count, 0),
      roles: MapSet.new(@roles),
      deadline: System.monotonic_time(:millisecond) + @default_timeout
    }

    {:ok, state}
  end

  @impl true
  def handle_call({:add, item}, _from, state) do
    if MapSet.member?(state.roles, item.role) do
      tags = Enum.map(item.tags, &String.trim/1)
      {:reply, :ok, %{state | count: state.count + length(tags)}}
    else
      {:reply, {:error, :forbidden}, state}
    end
  end

  def handle_call(:stats, _from, state), do: {:reply, Map.new(state), state}

  def handle_cast({:tag, tag}, state) when is_binary(tag) do
    {:noreply, %{state | tags: [tag | state.tags]}}
  end

  def handle_info(:tick, state) do
    now = System.monotonic_time(:millisecond)

    cond do
      now > state.deadline -> {:stop, :timeout, state}
      rem(now, 2) == 0 -> {:noreply, %{state | count: state.count + 1}}
      true -> {:noreply, state}
    end
  end

  defp summarize(%{count: 0}), do: :empty
  defp summarize(%{count: n}) when n < 10, do: {:small, n}
  defp summarize(%{count: n}), do: {:large, n, n * 2}

  defp maybe(bin, fun) when is_function(fun, 1), do: fun.(bin)
  defp maybe(_other, _fun), do: nil

  defmacro __using__(opts) do
    quote do
      @behaviour Helper
      def unquote(Keyword.get(opts, :name, :default))(), do: __MODULE__
    end
  end
end
