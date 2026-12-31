# API examples

Small programs to learn from, not products. They use no packages. Read [Building a dashboard](../../docs/dashboard.md) for the reasons behind them, and the [API reference](../../docs/api.md) for every field.

Both need the address of `bme-control` and its token. Leave the token out if the service runs without one on this machine.

```bash
export BME_CONTROL_URL=http://127.0.0.1:8080
export BME_API_TOKEN=your-token
```

## In a terminal

`watch.py` prints the state, the alarms, and each event. It needs Python 3.11 or later.

```bash
python3 examples/api/watch.py
```

It reads only. After a restart it does not remember which events it has already shown.

## In a browser

`server.mjs` holds the token and serves `index.html`. It needs Node 22 or later.

```bash
node examples/api/server.mjs
```

Then open `http://127.0.0.1:3000`. Set `PORT` to use another port.

The page shows programs, destinations, alarms, sound meters, and events, and it can start and stop one destination. It leaves out the slate, delays, the mixer, SRT statistics, and channel names. The server has no user accounts and no HTTPS, so it accepts connections from this machine only.
