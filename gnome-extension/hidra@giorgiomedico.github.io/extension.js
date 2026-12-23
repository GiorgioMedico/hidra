// Publishes the application in front on the session bus, for hidrad. Nothing else: no
// windows, no titles, no settings, and no log of what is in front.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const BUS_NAME = 'io.github.giorgiomedico.Hidra.Shell';
const OBJECT_PATH = '/io/github/giorgiomedico/Hidra/Shell';
const INTERFACE_XML = `
<node>
  <interface name="io.github.giorgiomedico.HidraShell1">
    <property name="ActiveApp" type="s" access="read"/>
  </interface>
</node>`;

// A .desktop id, as Gio.AppInfo gives it; `wm-class:<WM_CLASS>` for a window with none;
// "" for the desktop and the shell; the overview leaves the last one in place.
function activeApp() {
    const window = global.display.focus_window;
    if (window && window.get_window_type() === Meta.WindowType.DESKTOP)
        return '';
    const app = Shell.WindowTracker.get_default().focus_app;
    if (app && app.get_app_info())
        return app.get_id();
    const wmClass = window?.get_wm_class();
    return wmClass ? `wm-class:${wmClass}` : '';
}

export default class HidraExtension extends Extension {
    enable() {
        this._value = activeApp();
        this._dbus = Gio.DBusExportedObject.wrapJSObject(INTERFACE_XML, this);
        this._dbus.export(Gio.DBus.session, OBJECT_PATH);
        // The object first: whoever sees the name finds the property.
        this._nameId = Gio.bus_own_name_on_connection(Gio.DBus.session, BUS_NAME,
            Gio.BusNameOwnerFlags.NONE, null, null);
        const tracker = Shell.WindowTracker.get_default();
        this._trackerId = tracker.connect('notify::focus-app', () => this._update());
        this._displayId = global.display.connect('notify::focus-window', () => this._update());
    }

    disable() {
        if (this._trackerId)
            Shell.WindowTracker.get_default().disconnect(this._trackerId);
        if (this._displayId)
            global.display.disconnect(this._displayId);
        if (this._nameId)
            Gio.bus_unown_name(this._nameId);
        this._dbus?.unexport();
        this._trackerId = this._displayId = this._nameId = this._dbus = null;
        this._value = null;
    }

    get ActiveApp() {
        return this._value ?? '';
    }

    _update() {
        const value = activeApp();
        if (value === this._value)
            return;
        this._value = value;
        this._dbus.emit_property_changed('ActiveApp', GLib.Variant.new_string(value));
    }
}
