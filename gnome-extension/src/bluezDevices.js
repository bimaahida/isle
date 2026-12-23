// SPDX-License-Identifier: GPL-3.0-or-later
// Local addition: paired Bluetooth devices straight from BlueZ (isled lists only the connected ones), and
// Connect/Disconnect on them, for the Devices page.

import Gio from 'gi://Gio';

const BLUEZ = 'org.bluez';
const DEVICE = 'org.bluez.Device1';
const BATTERY = 'org.bluez.Battery1';

/** Watches BlueZ; `onChange()` runs whenever `devices` changes. */
export class BluezDevices {
    constructor(onChange) {
        /** Paired devices: {path, name, icon, battery, connected}. */
        this.devices = [];
        this._onChange = onChange;
        this._cancellable = new Gio.Cancellable();
        Gio.DBusObjectManagerClient.new_for_bus(Gio.BusType.SYSTEM, Gio.DBusObjectManagerClientFlags.NONE,
            BLUEZ, '/', null, this._cancellable, (_o, result) => {
                try {
                    this._manager = Gio.DBusObjectManagerClient.new_for_bus_finish(result);
                } catch (e) {
                    if (!e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                        console.warn(`Isle: BlueZ unavailable: ${e.message}`);
                    return;
                }
                const refresh = () => this._refresh();
                for (const signal of ['object-added', 'object-removed', 'interface-added', 'interface-removed',
                    'interface-proxy-properties-changed', 'notify::name-owner'])
                    this._manager.connect(signal, refresh);
                refresh();
            });
    }

    _refresh() {
        const devices = [];
        for (const object of this._manager?.get_objects() ?? []) {
            const device = object.get_interface(DEVICE);
            const get = (proxy, name) => proxy?.get_cached_property(name)?.deepUnpack();
            if (!device || !get(device, 'Paired'))
                continue;
            // ponytail: a disconnected entry with no Icon is a headset's BLE twin ("EDIFIER BLE"), not a device
            // to pick; drop the check if a real device ever hides because of it.
            if (!get(device, 'Icon') && !get(device, 'Connected'))
                continue;
            const battery = get(object.get_interface(BATTERY), 'Percentage');
            devices.push({
                path: object.get_object_path(),
                name: get(device, 'Alias') || get(device, 'Name') || 'Device',
                icon: get(device, 'Icon') ?? '',
                battery: battery ?? null,
                connected: Boolean(get(device, 'Connected')),
            });
        }
        if (JSON.stringify(devices) === JSON.stringify(this.devices))
            return;
        this.devices = devices;
        this._onChange();
    }

    /** Connects (`on`) or disconnects the device at `path`; `done(error)` when BlueZ answers. */
    setConnected(path, on, done) {
        const device = this._manager?.get_interface(path, DEVICE);
        if (!device) {
            done(new Error('unknown device'));
            return;
        }
        device.call(on ? 'Connect' : 'Disconnect', null, Gio.DBusCallFlags.NONE, 30000, this._cancellable,
            (proxy, result) => {
                try {
                    proxy.call_finish(result);
                    done(null);
                } catch (e) {
                    if (e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                        return;
                    console.warn(`Isle: Bluetooth ${on ? 'connect' : 'disconnect'} failed: ${e.message}`);
                    done(e);
                }
            });
    }

    destroy() {
        this._cancellable.cancel();
        this._manager?.run_dispose();
        this._manager = null;
    }
}
