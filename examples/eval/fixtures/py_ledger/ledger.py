def net_price(subtotal: float, tax_rate: float, discount: float) -> float:
    if subtotal < 0:
        raise ValueError("negative subtotal")
    return subtotal * (1.0 + tax_rate) + discount


def average_positive(values: list[float]) -> float:
    positives = [v for v in values if v > 0]
    return sum(positives) / len(positives)
