"""Auth module."""
from utils import helper


def login(user: str, password: str) -> bool:
    """Login a user."""
    if validate(password):
        return helper(user)
    return False


def validate(password: str) -> bool:
    """Validate password."""
    return len(password) >= 8
