"""Device adapters, separate from recognition and application interfaces."""

from .spool import PcmSpool
from .wasapi import WasapiRecording, list_devices

__all__ = ["PcmSpool", "WasapiRecording", "list_devices"]
