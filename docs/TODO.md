# To do, later

Things found and knowingly left, each with what it would take.

## Stopping the server on a number that overflows

The live server's build doesn't check integer overflow: a calculation past what its number can
hold wraps round to a wrong value and the game goes on with it. Stopping instead (Cargo's
`overflow-checks` in `[profile.release]`) was tried and taken out again: it also covers the
engine and networking libraries, where a counter that only runs out after days of running
(longer than their tests run) would restart the server under everyone instead of wrapping. A
precaution: no such counter is known, and no overflow of our own is either.

If it's wanted back: turn it on for our own crates only (`[profile.release.package.arena-server]`
and `arena-shared`), with matching entries so the browser build (`wasm-release`) and the perf
build (`bench`) stay without it.

## The networking library (lightyear 0.30.1)

Two problems in the library itself, not in our code and not fixable from it. Each needs a
fix upstream, or a patched copy of the crate.

- **A message in pieces is given room by what its sender says it is.** On the first piece of a
  split-up message the receiver allocates the whole of it from a count the sender declares
  (`lightyear_transport`, `channel/fragments/receive.rs`, `FragmentConstructor::new`), with no
  upper limit, and pieces that never complete are never thrown away on a reliable channel. One
  hand-made packet can make the server run out of memory. Wanted: a cap on the declared size,
  and a time after which an incomplete message is dropped.
- **A closed connection keeps its place.** When the server closes a client's connection (or the
  client just goes), the netcode layer keeps counting it toward the most clients it takes until
  a timeout written into the connect token, which the client makes itself and can set to never
  (`lightyear_netcode`, `server.rs`, `check_for_timeouts`). Enough connections opened and
  dropped fill the server for good. Wanted: a way to disconnect one client that frees its
  place, or tokens the server issues, or a limit on the timeout a token may ask for.

## One loop for every room

Every room is stepped by the one simulation loop, which is why rooms and monsters are capped.
To look into when the caps start to pinch: a loop per room, or players hosting from their own
machines with our server only introducing them to each other.
