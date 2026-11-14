"""metro verification harness.

A spec is a list of scenarios; each scenario records named checks against a
metro binary using only the public CLI. Checks are grouped into weighted
layers, so a missing feature loses its own group instead of cascading.
"""

__version__ = "1.0.0"
