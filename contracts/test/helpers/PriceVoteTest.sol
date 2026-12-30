// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BondEscrow} from "../../src/BondEscrow.sol";
import {CheckpointHolds} from "../../src/CheckpointHolds.sol";
import {CheckpointStore} from "../../src/CheckpointStore.sol";
import {OperatorRegistry} from "../../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../../src/OperatorSchedule.sol";
import {PriceVote} from "../../src/PriceVote.sol";
import {Vault} from "../../src/Vault.sol";
import {DisputeVaultStandIn} from "../mocks/DisputeVaultStandIn.sol";
import {MockArbSys} from "../mocks/MockArbSys.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "../mocks/MockPqVerifier.sol";
import {MockUSDC} from "../mocks/MockUSDC.sol";
import {checkpointTerms, postNextCheckpoint} from "./CheckpointSigning.sol";
import {RegistryTest} from "./RegistryTest.sol";
import {Vaults} from "./Vaults.sol";
import {BOND_BURN_BPS} from "./BondBurnTerms.sol";

/// @notice A vault naming its holds, a price vote over a bond escrow at the interim values and a second dispute contract
/// the tests act as, and the registry following the vault, whose staking contract weighs four stakers' votes, 40:30:20:10.
/// An `ArbSys` stand-in at 0x64 keys the staking history by its block number, which the tests move apart from
/// `block.number`. The vote's terms and rules are the deployment's values.
abstract contract PriceVoteTest is RegistryTest {
    MockArbSys internal constant ARB = MockArbSys(address(0x64));
    uint256 internal constant ENCLAVE_KEY = uint256(keccak256(abi.encodePacked("enclave")));
    uint256 internal constant NEXT_KEY = 0x5678;
    /// The interim bonds: the price bond, and the escrow's others.
    uint256 internal constant PRICE_BOND = 25_000e6;
    uint64 internal constant COMMIT = 12 hours;
    uint64 internal constant REVEAL = 12 hours;
    uint16 internal constant VOTE_QUORUM_BPS = 2_000;
    uint16 internal constant SLASH_BPS = 1_000;
    uint256 internal constant INCONCLUSIVE_FORFEIT_BPS = 2_000;
    uint256 internal constant TOTAL = 100_000e18;
    PriceVote.Answer internal constant NONE = PriceVote.Answer.None;
    PriceVote.Answer internal constant OUTSIDE = PriceVote.Answer.Outside;
    PriceVote.Answer internal constant INSIDE = PriceVote.Answer.Inside;
    PriceVote.Answer internal constant UNSURE = PriceVote.Answer.Inconclusive;

    CheckpointStore internal store;
    CheckpointHolds internal holds;
    BondEscrow internal escrow;
    PriceVote internal priceVote;
    MockUSDC internal usdc;

    address internal holdsDeployer = makeAddr("holds deployer");
    address internal voteDeployer = makeAddr("price vote deployer");
    address internal disputer = makeAddr("dispute contract");
    address internal challenger = makeAddr("challenger");
    address internal ann = makeAddr("ann");
    address internal ben = makeAddr("ben");
    address internal cy = makeAddr("cy");
    address internal dee = makeAddr("dee");

    function setUp() public virtual {
        vm.etch(address(ARB), address(new MockArbSys()).code);
        ARB.setBlockNumber(1_000);
        vm.warp(1_800_000_000);
        _deployRegistry();
        store = vault.checkpointStore();
        vm.prank(holdsDeployer);
        holds = new CheckpointHolds(vault);
        usdc = MockUSDC(address(vault.usdc()));
        escrow =
            new BondEscrow(usdc, address(vault), 5_000e6, PRICE_BOND, 25_000e6, INCONCLUSIVE_FORFEIT_BPS, 8, 30 days);
        vm.prank(voteDeployer);
        priceVote = new PriceVote(vault, escrow, _terms(), _bounds(), _rules(), BOND_BURN_BPS);
        _followVault();
        _govern(address(vault), abi.encodeCall(Vault.setRegistry, (address(registry))));
        _stake(ann, 40_000e18);
        _stake(ben, 30_000e18);
        _stake(cy, 20_000e18);
        _stake(dee, 10_000e18);
        _nextBlock();
        usdc.mint(challenger, 1_000 * PRICE_BOND);
        vm.prank(challenger);
        usdc.approve(address(priceVote), type(uint256).max);
    }

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](2);
        more[0] = vm.computeCreateAddress(voteDeployer, vm.getNonce(voteDeployer));
        more[1] = disputer;
    }

    function _vaultHolds() internal override returns (CheckpointHolds) {
        return CheckpointHolds(vm.computeCreateAddress(holdsDeployer, vm.getNonce(holdsDeployer)));
    }

    /// @dev The deployment's terms: twelve hours to commit and twelve to reveal, a 20% quorum and a 10% slash.
    function _terms() internal pure returns (PriceVote.Terms memory) {
        return PriceVote.Terms(COMMIT, REVEAL, VOTE_QUORUM_BPS, SLASH_BPS);
    }

    /// @dev The deployment's bounds: a window of 1 to 300 seconds and tolerances up to 500 bps.
    function _bounds() internal pure returns (PriceVote.RuleBounds memory) {
        return PriceVote.RuleBounds(1, 300, 500);
    }

    /// @dev The deployment's first rules: 30 seconds either side, and 5, 10, 10, 10, 10, 10, 10 and 15 bps.
    function _rules() internal pure returns (PriceVote.Rules memory rules) {
        rules.window = 30;
        rules.toleranceBps = [uint16(5), 10, 10, 10, 10, 10, 10, 15];
    }

    /// @dev Moves the Arbitrum block on by one, so what the last block changed is readable.
    function _nextBlock() internal {
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
    }

    /// @dev Posts the checkpoint at `seq` over the vault's latest, signed by the vault's signer.
    function _post(uint64 seq) internal {
        postNextCheckpoint(vault, seq, keccak256(abi.encode("root", seq)), ENCLAVE_KEY);
    }

    /// @dev A quote of market 1 from a crypto venue in the command at `seq`.
    function _quote(uint64 seq) internal view returns (PriceVote.Quote memory) {
        return PriceVote.Quote(seq, 1, "coinbase", "97012.25", uint64(block.timestamp * 1000), "");
    }

    /// @dev Opens a challenge of `quote` in checkpoint `checkpointSeq` as the challenger. The challenge specifies the
    /// current rule set version and price bond, in the same way as a challenger that has just read them.
    function _challenge(uint64 checkpointSeq, PriceVote.Quote memory quote) internal returns (uint256 id) {
        (uint256 rules, uint256 bond) = _current();
        vm.prank(challenger);
        id = priceVote.challenge(checkpointSeq, quote, rules, bond);
    }

    /// @dev Returns the current rule set version and price bond, which a challenger reads before it challenges.
    function _current() internal view returns (uint256 rules, uint256 bond) {
        (rules, bond) = (priceVote.rulesVersion(), escrow.bondOf(BondEscrow.Kind.Price));
    }

    /// @dev Posts the checkpoint at `seq` and challenges the quote in its last command.
    function _postAndChallenge(uint64 seq) internal returns (uint256 id) {
        _post(seq);
        id = _challenge(seq, _quote(seq));
    }

    function _salt(uint256 id, address voter) internal pure returns (bytes32) {
        return keccak256(abi.encode("salt", id, voter));
    }

    /// @dev Commits `voter` to `answer` in challenge `id` under its salt.
    function _commit(uint256 id, address voter, PriceVote.Answer answer) internal {
        bytes32 commitment = priceVote.commitmentOf(id, voter, answer, _salt(id, voter));
        vm.prank(voter);
        priceVote.commit(id, commitment);
    }

    function _reveal(uint256 id, address voter, PriceVote.Answer answer) internal {
        vm.prank(voter);
        priceVote.reveal(id, answer, _salt(id, voter));
    }

    /// @dev Warps to challenge `id`'s reveal period.
    function _toReveal(uint256 id) internal {
        vm.warp(priceVote.challengeOf(id).commitEnds);
    }

    /// @dev Warps to the end of challenge `id`'s reveal period.
    function _toEnd(uint256 id) internal {
        vm.warp(priceVote.challengeOf(id).revealEnds);
    }

    /// @dev Has the four stakers commit to `answers`, in order, then reveal those other than `None`, and warps to the
    /// end of the reveal period: a `None` answer is committed as inside and never revealed.
    function _vote(uint256 id, PriceVote.Answer[4] memory answers) internal {
        address[4] memory voters = [ann, ben, cy, dee];
        for (uint256 i; i < 4; ++i) {
            _commit(id, voters[i], answers[i] == PriceVote.Answer.None ? PriceVote.Answer.Inside : answers[i]);
        }
        _toReveal(id);
        for (uint256 i; i < 4; ++i) {
            if (answers[i] != PriceVote.Answer.None) _reveal(id, voters[i], answers[i]);
        }
        _toEnd(id);
    }

    /// @dev Settles each of the four stakers.
    function _settleAll(uint256 id) internal {
        address[4] memory voters = [ann, ben, cy, dee];
        for (uint256 i; i < 4; ++i) {
            priceVote.settle(id, voters[i]);
        }
    }

    /// @dev What a commitment of `weight` reserves: `SLASH_BPS` of it, rounded up.
    function _reserveOf(uint256 weight) internal pure returns (uint256) {
        return (weight * SLASH_BPS + 9_999) / 10_000;
    }

    /// @dev Has the registry follow a stand-in vault that names no dispute contract, as a move to another vault does
    /// once the guardian has retired this vault's signer: `Staking` then refuses this vault's dispute contracts.
    function _followStandIn() internal {
        DisputeVaultStandIn standIn = new DisputeVaultStandIn(makeAddr("stand-in signer"), vault.pqVerifier());
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setCustody, (address(standIn), OperatorSchedule(address(0))))
        );
    }

    /// @dev A second vault naming its holds and a price vote over it, with no registry, and a checkpoint posted on it
    /// at `seq`.
    function _bareStack() internal returns (PriceVote bare, uint64 seq) {
        address deployer = makeAddr("bare deployer");
        address predictedHolds = vm.computeCreateAddress(deployer, vm.getNonce(deployer));
        address[] memory disputes = new address[](1);
        disputes[0] = vm.computeCreateAddress(deployer, vm.getNonce(deployer) + 2);
        CheckpointStore.Terms memory terms = checkpointTerms();
        terms.holds = CheckpointHolds(predictedHolds);
        Vault other = Vaults.deploy(
            usdc,
            vm.addr(ENCLAVE_KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            terms,
            disputes
        );
        vm.startPrank(deployer);
        new CheckpointHolds(other);
        BondEscrow otherEscrow = new BondEscrow(usdc, address(other), PRICE_BOND, PRICE_BOND, PRICE_BOND, 2_000, 8, 1);
        bare = new PriceVote(other, otherEscrow, _terms(), _bounds(), _rules(), BOND_BURN_BPS);
        vm.stopPrank();
        require(address(bare) == disputes[0], "the bare vote is named");
        seq = 10;
        postNextCheckpoint(other, seq, keccak256("bare root"), ENCLAVE_KEY);
        vm.prank(challenger);
        usdc.approve(address(bare), type(uint256).max);
    }

    /// @dev A second price vote over the vault with one-minute periods, which the timelock names a dispute contract,
    /// so a vote resolves inside its checkpoint's window; the challenger approves it.
    function _shortVote() internal returns (PriceVote short) {
        PriceVote.Terms memory terms = PriceVote.Terms(1 minutes, 1 minutes, VOTE_QUORUM_BPS, SLASH_BPS);
        short = new PriceVote(vault, escrow, terms, _bounds(), _rules(), BOND_BURN_BPS);
        _govern(address(store), abi.encodeCall(CheckpointStore.addDisputeContract, (address(short))));
        vm.prank(challenger);
        usdc.approve(address(short), type(uint256).max);
    }
}
