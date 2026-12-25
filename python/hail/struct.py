"""The Python value of a struct, and of a row of a table."""

from __future__ import annotations

from collections.abc import Iterator, Mapping
from typing import Any


class Struct(Mapping[str, Any]):
    """Fields by name, which are read as `s.x` or `s['x']`."""

    def __init__(self, **fields: Any):
        self.__dict__["_fields"] = fields

    def __getitem__(self, name: str) -> Any:
        return self._fields[name]

    def __getattr__(self, name: str) -> Any:
        try:
            return self.__dict__["_fields"][name]
        except KeyError:
            raise AttributeError(f"the struct has no field {name}") from None

    def __setattr__(self, name: str, value: Any) -> None:
        raise AttributeError("a struct cannot be changed")

    def __iter__(self) -> Iterator[str]:
        return iter(self._fields)

    def __len__(self) -> int:
        return len(self._fields)

    def __hash__(self) -> int:
        return hash(tuple(self._fields.items()))

    def __repr__(self) -> str:
        fields = ", ".join(f"{name}={value!r}" for name, value in self._fields.items())
        return f"Struct({fields})"


def of_arrow(value: Any) -> Any:
    """What `pyarrow` gives for a value, with its dicts as structs."""
    if isinstance(value, dict):
        return Struct(**{name: of_arrow(field) for name, field in value.items()})
    if isinstance(value, list):
        return [of_arrow(element) for element in value]
    return value
