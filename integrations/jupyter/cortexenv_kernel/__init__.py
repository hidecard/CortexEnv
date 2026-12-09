"""CortexEnv Jupyter kernel — cells execute in the CortexEnv sandbox.

Public surface: :class:`CortexEnvKernel` (an ipykernel ``Kernel``) and
:func:`execute_code` (the plain-urllib HTTP call, testable without
Jupyter — see ``tests/test_kernel.py``).
"""

from .kernel import CortexEnvKernel, CortexEnvError, execute_code

__version__ = "0.1.0"
__all__ = ["CortexEnvKernel", "CortexEnvError", "execute_code"]
