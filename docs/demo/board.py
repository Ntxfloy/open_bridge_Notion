"""Call a local symbol through an alias so that text search is not enough."""

from tasks import pending_labels as visible


def label_strip(cards, limit=3):
    """Format the titles for one row of a task board."""
    return " · ".join(visible(cards, limit)) or "No open tasks"
