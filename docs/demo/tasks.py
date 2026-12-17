"""Small, in-memory fixture for trying code navigation. No external dependencies."""


def pending_labels(cards, limit=3):
    """Keep up to limit open titles in the input order."""
    if limit < 0:
        raise ValueError("limit must not be negative")
    labels = [title for title, done in cards if not done]
    return labels[:limit]
