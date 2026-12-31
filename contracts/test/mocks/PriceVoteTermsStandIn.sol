// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BondEscrow} from "../../src/BondEscrow.sol";
import {PriceVote} from "../../src/PriceVote.sol";
import {Vault} from "../../src/Vault.sol";

/// @notice The reads `BondAppeal` makes of the vault's price vote when it is deployed: the vault, the escrow and the
/// vote's terms. Tests whose vault names no holds, which a real `PriceVote` needs, deploy the appeal contract over it.
contract PriceVoteTermsStandIn {
    Vault public immutable vault;
    BondEscrow public immutable escrow;
    uint64 private immutable commitPeriod;
    uint64 private immutable revealPeriod;
    uint16 private immutable quorumBps;
    uint16 private immutable slashBps;

    constructor(Vault vault_, BondEscrow escrow_, PriceVote.Terms memory terms_) {
        (vault, escrow) = (vault_, escrow_);
        (commitPeriod, revealPeriod, quorumBps, slashBps) =
        (terms_.commit, terms_.reveal, terms_.quorumBps, terms_.slashBps);
    }

    function terms() external view returns (PriceVote.Terms memory) {
        return PriceVote.Terms(commitPeriod, revealPeriod, quorumBps, slashBps);
    }
}
