"""Entry point for ``python -m cortexenv_kernel`` (the kernelspec argv)."""

from ipykernel.kernelapp import IPKernelApp

from .kernel import CortexEnvKernel

if __name__ == "__main__":
    IPKernelApp.launch_instance(kernel_class=CortexEnvKernel)
