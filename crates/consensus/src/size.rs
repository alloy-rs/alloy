//! Trait for calculating a heuristic for the in-memory size of a struct.

use crate::{
    transaction::TxEip4844Sidecar, EthereumTxEnvelope, Header, Receipt, TxEip1559, TxEip2930,
    TxEip4844, TxEip4844Variant, TxEip4844WithSidecar, TxEip7702, TxEip8141, TxLegacy, TxType,
};
use alloc::vec::Vec;
use alloy_eips::eip4895::Withdrawals;
use alloy_primitives::{LogData, Signature, TxHash, B256};

/// Trait for calculating a heuristic for the in-memory size of a struct.
#[auto_impl::auto_impl(&, Arc, Box)]
pub trait InMemorySize {
    /// Returns a heuristic for the in-memory size of a struct.
    fn size(&self) -> usize;
}

impl<T: InMemorySize> InMemorySize for crate::Signed<T> {
    fn size(&self) -> usize {
        T::size(self.tx()) + self.signature().size() + core::mem::size_of::<B256>()
    }
}

/// Implement `InMemorySize` for a type with `size_of`
macro_rules! impl_in_mem_size_size_of {
    ($($ty:ty),*) => {
        $(
            impl InMemorySize for $ty {
                #[inline]
                fn size(&self) -> usize {
                    core::mem::size_of::<Self>()
                }
            }
        )*
    };
}

impl_in_mem_size_size_of!(Signature, TxHash, TxType);

/// Implement `InMemorySize` for a type with a native `size` method.
macro_rules! impl_in_mem_size {
    ($($ty:ty),*) => {
        $(
            impl InMemorySize for $ty {
                #[inline]
                fn size(&self) -> usize {
                   Self::size(self)
                }
            }
        )*
    };
}

impl_in_mem_size!(Header, TxLegacy, TxEip2930, TxEip1559, TxEip7702, TxEip8141, TxEip4844);

impl<T: TxEip4844Sidecar> InMemorySize for TxEip4844Variant<T> {
    #[inline]
    fn size(&self) -> usize {
        Self::size(self)
    }
}

impl<T: TxEip4844Sidecar> InMemorySize for TxEip4844WithSidecar<T> {
    #[inline]
    fn size(&self) -> usize {
        Self::size(self)
    }
}

impl InMemorySize for Receipt {
    fn size(&self) -> usize {
        let Self { status, cumulative_gas_used, logs } = self;
        core::mem::size_of_val(status)
            + core::mem::size_of_val(cumulative_gas_used)
            + logs.iter().map(|log| log.size()).sum::<usize>()
    }
}

impl InMemorySize for LogData {
    fn size(&self) -> usize {
        self.data.len() + core::mem::size_of_val(self.topics())
    }
}

impl<T: InMemorySize> InMemorySize for alloy_primitives::Log<T> {
    fn size(&self) -> usize {
        core::mem::size_of_val(&self.address) + self.data.size()
    }
}

impl<T: InMemorySize> InMemorySize for EthereumTxEnvelope<T> {
    /// Returns the inline size of the envelope, which is sized for its largest variant, plus the
    /// heap memory of the contained transaction.
    fn size(&self) -> usize {
        let (size, inline) = match self {
            Self::Legacy(tx) => (tx.tx().size(), core::mem::size_of_val(tx.tx())),
            Self::Eip2930(tx) => (tx.tx().size(), core::mem::size_of_val(tx.tx())),
            Self::Eip1559(tx) => (tx.tx().size(), core::mem::size_of_val(tx.tx())),
            Self::Eip4844(tx) => (tx.tx().size(), core::mem::size_of_val(tx.tx())),
            Self::Eip7702(tx) => (tx.tx().size(), core::mem::size_of_val(tx.tx())),
        };
        core::mem::size_of::<Self>() + size.saturating_sub(inline)
    }
}

impl<T: InMemorySize, H: InMemorySize> InMemorySize for crate::BlockBody<T, H> {
    /// Calculates a heuristic for the in-memory size of the block body
    #[inline]
    fn size(&self) -> usize {
        self.transactions.iter().map(T::size).sum::<usize>()
            + self.ommers.iter().map(H::size).sum::<usize>()
            + self
                .withdrawals
                .as_ref()
                .map_or(core::mem::size_of::<Option<Withdrawals>>(), Withdrawals::total_size)
    }
}

impl<T: InMemorySize, H: InMemorySize> InMemorySize for crate::Block<T, H> {
    #[inline]
    fn size(&self) -> usize {
        self.header.size() + self.body.size()
    }
}

impl<T: InMemorySize> InMemorySize for Vec<T> {
    fn size(&self) -> usize {
        self.iter().map(T::size).sum::<usize>()
    }
}

impl InMemorySize for u64 {
    fn size(&self) -> usize {
        core::mem::size_of::<Self>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Signed;

    // ensures we don't have any recursion in the `InMemorySize` impls
    #[test]
    fn no_in_memory_no_recursion() {
        fn assert_no_recursion<T: InMemorySize + Default>() {
            let _ = T::default().size();
        }
        assert_no_recursion::<Header>();
        assert_no_recursion::<TxLegacy>();
        assert_no_recursion::<TxEip2930>();
        assert_no_recursion::<TxEip1559>();
        assert_no_recursion::<TxEip7702>();
        assert_no_recursion::<TxEip8141>();
        assert_no_recursion::<TxEip4844>();
    }

    #[test]
    fn envelope_size_is_inline_size_plus_heap() {
        type Envelope = EthereumTxEnvelope<TxEip4844>;
        let inline = core::mem::size_of::<Envelope>();
        let sig = Signature::test_signature();

        let legacy = |input: usize| {
            let tx = TxLegacy { input: vec![0u8; input].into(), ..Default::default() };
            Envelope::Legacy(Signed::new_unhashed(tx, sig))
        };
        assert_eq!(legacy(0).size(), inline);
        assert_eq!(legacy(100).size(), inline + 100);

        let eip1559 = |input: usize| {
            let tx = TxEip1559 { input: vec![0u8; input].into(), ..Default::default() };
            Envelope::Eip1559(Signed::new_unhashed(tx, sig))
        };
        assert_eq!(eip1559(0).size(), inline);
        assert_eq!(eip1559(100).size(), inline + 100);

        let eip4844 = TxEip4844 { input: vec![0u8; 10].into(), ..Default::default() };

        let with_sidecar =
            EthereumTxEnvelope::<TxEip4844WithSidecar>::Eip4844(Signed::new_unhashed(
                TxEip4844WithSidecar::from_tx_and_sidecar(eip4844.clone(), Default::default()),
                sig,
            ));
        let inline = core::mem::size_of::<EthereumTxEnvelope<TxEip4844WithSidecar>>();
        assert_eq!(with_sidecar.size(), inline + 10);

        let variant = EthereumTxEnvelope::<TxEip4844Variant>::Eip4844(Signed::new_unhashed(
            TxEip4844Variant::TxEip4844(eip4844),
            sig,
        ));
        let inline = core::mem::size_of::<EthereumTxEnvelope<TxEip4844Variant>>();
        assert_eq!(variant.size(), inline + 10);
    }
}
