Fixtures for the Windows-only launchers (Rockstar Games Launcher, Battle.net, Humble app).

They are built from the publicly documented on-disk formats, not copied from a real
install, and are UNVERIFIED until checked against real launcher files:
- Battle.net: Agent/product.db is a protobuf message; installed games appear as
  ProductInstall { uid, product_code, settings { install_path, ... } }. The tests build
  such bytes in code (see src/launchers/battlenet.rs).
- Humble app: AppData/Roaming/Humble App/config.json with a "game-collection-4" list whose
  entries carry "gameName", "status" and "filePath".
- Rockstar Games Launcher: each game is a folder under Program Files/Rockstar Games.
