//! Platzhalter fuer ord-metaprotocols' Bitcoin-only BRC-20-Teile (native Ausfuehrung, programmable, predeploy, Unicode 17).
//! Auf Litecoin sind sie aus: `TokenProtocol.engine` ist immer None (der Typ `Engine` hat keinen Wert) und `predeploy`
//! immer false. Die Funktionen hier werden deshalb nie erreicht; sie stehen nur, damit tokens.rs Zeile fuer Zeile wie die
//! Referenz bleibt. Mit Bitcoin (spaeter, Nutzer 2026-12-06) kommen die echten Module.

pub mod execution {
    use crate::meta::{error::Result, types::BlockRef};
    use serde_json::Value;

    pub const PROFILE: &str = "brc20-native-unavailable";
    pub const HISTORY: u32 = 0;
    pub const DESTINATION: &str = "";
    pub const ACTIVATION: u32 = u32::MAX;
    pub const ALL_TICKERS: u32 = u32::MAX;

    /// Kein Wert moeglich: auf Litecoin gibt es keine BRC-20-Ausfuehrung
    pub enum Engine {}

    impl Engine {
        pub fn execute(
            &self,
            _block: &BlockRef,
            _method: &str,
            _arguments: Vec<Value>,
            _inscription: &str,
            _extra: Vec<Value>,
        ) -> Result<()> {
            match *self {}
        }
    }
}

pub mod unicode {
    pub const VERSION: (u8, u8, u8) = (17, 0, 0);
    pub fn lowercase(_value: &str) -> String {
        unreachable!("BRC-20 native lowercase is Bitcoin only")
    }
}

pub mod programmable {
    use super::execution::Engine;
    use crate::meta::{
        error::Result,
        plugins::{Applied, PluginState},
        types::{BlockRef, InscriptionEvent, Owner},
    };
    use serde_json::Value;

    pub fn refunds(_block: &BlockRef, _state: &mut PluginState<'_, '_>) -> Result<Applied> {
        unreachable!("programmable BRC-20 is Bitcoin only")
    }
    pub fn trace(_block: &BlockRef, _state: &mut PluginState<'_, '_>, engine: &Engine) -> Result<()> {
        match *engine {}
    }
    pub fn spend(
        _block: &BlockRef,
        _event: &InscriptionEvent,
        _state: &mut PluginState<'_, '_>,
        engine: &Engine,
    ) -> Result<Option<Applied>> {
        match *engine {}
    }
    pub fn create_program(
        _block: &BlockRef,
        _event: &InscriptionEvent,
        _value: &Value,
        _owner: &Owner,
        _state: &mut PluginState<'_, '_>,
    ) -> Result<Applied> {
        unreachable!("programmable BRC-20 is Bitcoin only")
    }
    pub fn create_withdrawal(
        _event: &InscriptionEvent,
        _value: &Value,
        _owner: &Owner,
        _state: &mut PluginState<'_, '_>,
    ) -> Result<Applied> {
        unreachable!("programmable BRC-20 is Bitcoin only")
    }
}

pub mod predeploy {
    use crate::meta::{config::Network, types::Owner};
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct Predeploy {
        pub inscription_id: String,
        pub predeployer: Owner,
        pub hash: String,
        pub block_height: u32,
    }

    impl Predeploy {
        pub fn parse(_network: Network, _height: u32, _id: &str, _owner: &Owner, _value: &Value) -> Option<Self> {
            unreachable!("BRC-20 predeploy is Bitcoin only")
        }
        pub fn event_row(&self) -> String {
            unreachable!("BRC-20 predeploy is Bitcoin only")
        }
        pub fn event(&self) -> Value {
            unreachable!("BRC-20 predeploy is Bitcoin only")
        }
        pub fn permits_deployment(&self, _network: Network, _height: u32, _original: &str, _salt: &str) -> bool {
            unreachable!("BRC-20 predeploy is Bitcoin only")
        }
    }

    pub fn valid_ticker(_ticker: &str) -> bool {
        unreachable!("BRC-20 predeploy is Bitcoin only")
    }
    pub fn activation(_network: Network) -> u32 {
        unreachable!("BRC-20 predeploy is Bitcoin only")
    }
}
