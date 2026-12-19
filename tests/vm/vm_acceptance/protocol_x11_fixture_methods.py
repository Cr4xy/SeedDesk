from __future__ import annotations
from .operation import operation_scope
from .xwayland import ForegroundXLogo, verify_x11_application

class ProtocolX11FixtureBackend:

    def verify_x11_application(self, *, deadline):
        with operation_scope(deadline, guest=self._guest) as bound:
            if self._foreground_xlogo is not None:
                raise RuntimeError("the installed foreground X logo experiment was already attempted")
            terminal = self.original_terminal(deadline=bound)
            self._foreground_xlogo = ForegroundXLogo(self._guest, self._bridge, terminal)
            verify_x11_application(self._guest, foreground=self._foreground_xlogo, deadline=bound)

    def verify_gtk_color_chooser(self, *, deadline):
        from .color_picker import GtkColorPickerWitness
        with operation_scope(deadline, guest=self._guest) as bound:
            if self._color_picker is not None:
                raise RuntimeError("GTK color witness was already attempted")
            terminal = self.original_terminal(deadline=bound)
            self._color_picker = GtkColorPickerWitness(self._guest, self._bridge, terminal)
            self._color_picker.run(deadline=bound)
