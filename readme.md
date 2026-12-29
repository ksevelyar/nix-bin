# Nix Bin

Nix Bin is a lightweight binary cache for resource-constrained servers, such
as a VPS with one CPU and 1 GB of RAM.

NARs are compressed on the client and streamed to the server. When the
storage limit is reached, the server evicts the oldest entries to make room.
The default limit is 10 GiB.

The project is in an early stage of development.
