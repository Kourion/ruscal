import pytest

from pantry.core import Pantry, restock


def test_restock():
    pantry = Pantry([])
    restock(pantry)
    with pytest.raises(KeyError):
        pantry.cook("fry")
