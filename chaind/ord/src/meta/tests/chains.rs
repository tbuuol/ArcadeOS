//! tests/chains.rs (ord-metaprotocols 0.1.1), Litecoin-Teil: chain_specific_token_tags_names_and_maps_share_atomic_undo
//! nur mit Litecoin (die Fremd-Tags brc-20/drc-20 werden weiter abgewiesen). Nicht hier: Bitcoin/Dogecoin, AuxPoW,
//! Doginals, CLI-Voreinstellungen (Bitcoin).
use super::*;
use crate::meta::plugins::tokens::Balance;

#[test]
fn chain_specific_token_tags_names_and_maps_share_atomic_undo() {
    for (chain, id, tag, maps, suffix, names) in [(
        Chain::Litecoin,
        "ltc20",
        "ltc-20",
        "litemaps",
        "litemap",
        Some(("ltc_names", "ltc")),
    )] {
        let registry = Registry::for_chain(chain, &[]).unwrap();
        let store = store_with(Network::Regtest, &registry);
        let block = chain::block_ref(0, &genesis(Network::Regtest));
        store
            .commit(block.clone(), |state| {
                let messages = [
                    format!(r#"{{"p":"{tag}","op":"deploy","tick":"TEST","max":"100","dec":"0"}}"#),
                    format!(r#"{{"p":"{tag}","op":"mint","tick":"TEST","amt":"60"}}"#),
                    format!(r#"{{"p":"{tag}","op":"transfer","tick":"TEST","amt":"40"}}"#),
                    format!("0.{suffix}"),
                ];
                for (index, body) in messages.iter().enumerate() {
                    registry.apply(
                        &block,
                        &event(index as u32, Some(body), Some(owner(1))),
                        state,
                    )?;
                }
                for (index, bad_tag) in ["brc-20", "ltc-20", "drc-20"]
                    .into_iter()
                    .filter(|p| *p != tag)
                    .enumerate()
                {
                    let body =
                        format!(r#"{{"p":"{bad_tag}","op":"deploy","tick":"FAIL","max":"1"}}"#);
                    registry.apply(
                        &block,
                        &event(20 + index as u32, Some(&body), Some(owner(1))),
                        state,
                    )?;
                }
                if let Some((_, suffix)) = names {
                    registry.apply(
                        &block,
                        &event(30, Some(&format!("Alice.{suffix}")), Some(owner(1))),
                        state,
                    )?;
                    registry.apply(
                        &block,
                        &event(
                            31,
                            Some(&format!("{{p:'sns',op:'reg',name:'alice.{suffix}'}}")),
                            Some(owner(2)),
                        ),
                        state,
                    )?;
                }
                for body in [
                    format!("00.{suffix}"),
                    format!("1.{suffix}"),
                    format!("0.{suffix}s"),
                ] {
                    registry.apply(&block, &event(40, Some(&body), Some(owner(2))), state)?;
                }
                Ok(BlockStats::default())
            })
            .unwrap();
        assert!(store
            .query_json(format!("plugin/{id}/token/fail").as_bytes())
            .unwrap()
            .is_none());
        let key = format!("plugin/{id}/balance/test/{}", owner(1).script);
        let balance: Balance =
            serde_json::from_value(store.query_json(key.as_bytes()).unwrap().unwrap()).unwrap();
        assert_eq!((balance.available.0, balance.reserved.0), (20, 40));
        assert_eq!(
            store
                .query_json(format!("plugin/{maps}/claim/0").as_bytes())
                .unwrap()
                .unwrap()["inscription"]["id"],
            event(3, None, None).inscription.id
        );
        if let Some((id, suffix)) = names {
            assert_eq!(
                store
                    .query_json(format!("plugin/{id}/name/alice.{suffix}").as_bytes())
                    .unwrap()
                    .unwrap()["inscription"]["id"],
                event(30, None, None).inscription.id
            );
        }
        let before = store.snapshot_hash().unwrap();
        let next = BlockRef {
            height: 1,
            hash: format!("{:064x}", 1),
            previous_hash: block.hash,
            timestamp: 1,
        };
        store
            .commit(next.clone(), |state| {
                let mut moved = event(2, None, Some(owner(2)));
                moved.inscription.id = event(2, None, None).inscription.id;
                registry.apply(&next, &moved, state)?;
                Ok(BlockStats::default())
            })
            .unwrap();
        let balance: Balance = serde_json::from_value(
            store
                .query_json(format!("plugin/{id}/balance/test/{}", owner(2).script).as_bytes())
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(balance.available.0, 40);
        store.rollback_tip().unwrap();
        assert_eq!(store.snapshot_hash().unwrap(), before);
    }
}
