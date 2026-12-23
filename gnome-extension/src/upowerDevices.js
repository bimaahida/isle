// SPDX-License-Identifier: GPL-3.0-or-later
// Local addition: wireless peripherals UPower knows but BlueZ does not (a Logitech mouse on its USB receiver),
// shaped like isled's Bluetooth devices ({path, name, icon, battery}) so the Devices page and Home show them too.

import Gio from 'gi://Gio';

const UPOWER = 'org.freedesktop.UPower';
const DEVICE = 'org.freedesktop.UPower.Device';

/** UPower's device Type to the icon name BlueZ would give it. Other types (laptop battery, AC, UPS...) are skipped. */
const ICONS = {
    5: 'input-mouse', 6: 'input-keyboard', 10: 'input-tablet', 12: 'input-gaming', 13: 'input-tablet',
    14: 'input-touchpad', 17: 'audio-headset', 18: 'audio-speakers', 19: 'audio-headphones', 22: 'input-gaming',
};

// ponytail: coarse BatteryLevel (devices that report "full/high/low" instead of a real percentage) mapped to a
// rough percent for the pill; give the card a level label instead if the number reads as too precise.
const LEVELS = {3: 20, 4: 5, 6: 50, 7: 75, 8: 100};

/** Watches UPower; `onChange()` runs whenever `devices` changes. */
export class UPowerDevices {
    constructor(onChange) {
        this.devices = [];
        this._onChange = onChange;
        this._proxies = new Map();
        this._cancellable = new Gio.Cancellable();
        Gio.DBusProxy.new_for_bus(Gio.BusType.SYSTEM, Gio.DBusProxyFlags.DO_NOT_LOAD_PROPERTIES, null,
            UPOWER, '/org/freedesktop/UPower', UPOWER, this._cancellable, (_o, result) => {
                try {
                    this._upower = Gio.DBusProxy.new_for_bus_finish(result);
                } catch (e) {
                    if (!e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                        console.warn(`Isle: UPower unavailable: ${e.message}`);
                    return;
                }
                this._upower.connect('g-signal', (_p, _s, signal, params) => {
                    const [path] = params.deepUnpack();
                    if (signal === 'DeviceAdded')
                        this._add(path);
                    else if (signal === 'DeviceRemoved')
                        this._remove(path);
                });
                this._upower.call('EnumerateDevices', null, Gio.DBusCallFlags.NONE, -1, this._cancellable,
                    (proxy, res) => {
                        try {
                            const [paths] = proxy.call_finish(res).deepUnpack();
                            paths.forEach(path => this._add(path));
                        } catch (e) {
                            if (!e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                                console.warn(`Isle: UPower EnumerateDevices failed: ${e.message}`);
                        }
                    });
            });
    }

    _add(path) {
        if (this._proxies.has(path))
            return;
        Gio.DBusProxy.new_for_bus(Gio.BusType.SYSTEM, Gio.DBusProxyFlags.NONE, null, UPOWER, path, DEVICE,
            this._cancellable, (_o, result) => {
                let proxy;
                try {
                    proxy = Gio.DBusProxy.new_for_bus_finish(result);
                } catch {
                    return;
                }
                if (this._proxies.has(path))
                    return;
                this._proxies.set(path, proxy);
                proxy.connect('g-properties-changed', () => this._refresh());
                this._refresh();
            });
    }

    _remove(path) {
        const proxy = this._proxies.get(path);
        if (!proxy)
            return;
        this._proxies.delete(path);
        proxy.run_dispose();
        this._refresh();
    }

    _refresh() {
        const devices = [];
        for (const [path, proxy] of this._proxies) {
            const get = name => proxy.get_cached_property(name)?.deepUnpack();
            const icon = ICONS[get('Type')];
            // Bluetooth devices already come from isled through BlueZ: not twice.
            if (!icon || get('PowerSupply') || !get('IsPresent') || String(get('NativePath')).startsWith('/org/bluez'))
                continue;
            const level = get('BatteryLevel');
            devices.push({
                path,
                name: get('Model') || 'Device',
                icon,
                battery: level > 1 ? LEVELS[level] ?? null : Math.round(get('Percentage') ?? NaN) || null,
            });
        }
        if (JSON.stringify(devices) === JSON.stringify(this.devices))
            return;
        this.devices = devices;
        this._onChange();
    }

    destroy() {
        this._cancellable.cancel();
        for (const proxy of this._proxies.values())
            proxy.run_dispose();
        this._proxies.clear();
        this._upower?.run_dispose();
        this._upower = null;
    }
}
