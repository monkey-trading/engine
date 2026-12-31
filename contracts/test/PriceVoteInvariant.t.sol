// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {PriceVote} from "../src/PriceVote.sol";
import {Staking} from "../src/Staking.sol";
import {Vault} from "../src/Vault.sol";
import {MockArbSys} from "./mocks/MockArbSys.sol";
import {postNextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {PriceVoteTest} from "./helpers/PriceVoteTest.sol";

/// @notice Drives price votes over four stakers: challenges of fresh checkpoints, commitments, reveals and silences,
/// resolutions, strikes by another dispute and the closes they bring, unstakes, reservations held elsewhere,
/// settlements and claims, and time.
contract PriceVoteHandler is Test {
    MockArbSys internal constant ARB = MockArbSys(address(0x64));
    uint256 internal constant MAX_CHALLENGES = 6;

    PriceVote internal immutable priceVote;
    Staking internal immutable staking;
    CheckpointStore internal immutable store;
    Vault internal immutable vault;
    address internal immutable challenger;
    address internal immutable disputer;
    uint256 internal immutable signerKey;
    address[4] internal voters;

    uint64 internal nextSeq = 10;
    uint256[] public ids;
    /// @dev Each commitment's intended answer, revealed unless `None`.
    mapping(uint256 id => mapping(address voter => PriceVote.Answer)) internal intended;

    constructor(
        PriceVote priceVote_,
        Vault vault_,
        address challenger_,
        address disputer_,
        uint256 signerKey_,
        address[4] memory voters_
    ) {
        priceVote = priceVote_;
        vault = vault_;
        store = vault_.checkpointStore();
        staking = vault_.registry().staking();
        (challenger, disputer, signerKey, voters) = (challenger_, disputer_, signerKey_, voters_);
    }

    function idCount() external view returns (uint256) {
        return ids.length;
    }

    function voter(uint256 i) external view returns (address) {
        return voters[i];
    }

    function open(uint32 market) external {
        if (ids.length >= MAX_CHALLENGES || vault.checkpointSigner() == address(0)) return;
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        uint64 seq = nextSeq;
        nextSeq += 10;
        postNextCheckpoint(vault, seq, keccak256(abi.encode("root", seq)), signerKey);
        PriceVote.Quote memory quote = PriceVote.Quote(seq, market, "coinbase", "1.5", uint64(block.timestamp), "");
        (uint256 rules, uint256 bond) = (priceVote.rulesVersion(), priceVote.escrow().bondOf(BondEscrow.Kind.Price));
        vm.prank(challenger);
        ids.push(priceVote.challenge(seq, quote, rules, bond));
    }

    /// @dev Commits a voter, or with `voterSeed % 5 == 4` each voter, to the answers `answers` packs a byte each.
    function commit(uint256 idSeed, uint256 voterSeed, uint32 answers) external {
        if (ids.length == 0) return;
        uint256 id = _pick(idSeed);
        for (uint256 i; i < 4; ++i) {
            if (_picks(voterSeed, i)) _commit(id, voters[i], PriceVote.Answer(uint8(answers >> (8 * i)) % 4));
        }
    }

    /// @dev Reveals a voter's intended answer, or each voter's.
    function reveal(uint256 idSeed, uint256 voterSeed) external {
        if (ids.length == 0) return;
        uint256 id = _pick(idSeed);
        for (uint256 i; i < 4; ++i) {
            if (_picks(voterSeed, i)) _reveal(id, voters[i]);
        }
    }

    /// @dev Runs the latest challenge's vote through: each voter commits to the answer `answers` packs for it, then,
    /// at the commit period's end, reveals it unless it is `None`, and time moves to the reveal period's end.
    function vote(uint32 answers) external {
        if (ids.length == 0) return;
        uint256 id = ids[ids.length - 1];
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        if (c.status != PriceVote.Status.Open || block.timestamp >= c.commitEnds) return;
        for (uint256 i; i < 4; ++i) {
            _commit(id, voters[i], PriceVote.Answer(uint8(answers >> (8 * i)) % 4));
        }
        _warpTo(c.commitEnds);
        for (uint256 i; i < 4; ++i) {
            _reveal(id, voters[i]);
        }
        _warpTo(c.revealEnds);
    }

    function resolve(uint256 idSeed) external {
        if (ids.length == 0) return;
        uint256 id = _pick(idSeed);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        if (c.status != PriceVote.Status.Open || block.timestamp < c.revealEnds) return;
        priceVote.resolve(id);
    }

    function close(uint256 idSeed) external {
        if (ids.length == 0) return;
        uint256 id = _pick(idSeed);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        CheckpointStore.Stored memory record = store.checkpointAt(c.checkpointSeq);
        bool standing = record.signer != address(0) && record.postedAt == c.postedAt && record.points == c.points;
        if (c.status != PriceVote.Status.Open || standing) return;
        priceVote.close(id);
    }

    /// @dev Another dispute strikes the epoch in force, rarely.
    function strikeElsewhere(uint8 seed) external {
        if (seed % 32 != 0) return;
        uint64 epoch = vault.signerEpoch();
        vm.prank(disputer);
        store.strike(epoch);
    }

    function startUnstake(uint256 voterSeed, uint256 amount) external {
        address account = voters[voterSeed % 4];
        uint256 staked = staking.stakes(account);
        if (staked == 0) return;
        vm.prank(account);
        staking.startUnstake(bound(amount, 1, staked));
    }

    /// @dev Another dispute reserves up to half a voter's free stake.
    function reserveElsewhere(uint256 voterSeed, uint256 amount) external {
        address account = voters[voterSeed % 4];
        (uint256 pending,) = staking.unstakes(account);
        uint256 slashable = staking.stakes(account) + pending;
        uint256 held = staking.reserved(account);
        if (slashable <= held) return;
        vm.prank(disputer);
        staking.reserve(account, bound(amount, 1, (slashable - held + 1) / 2));
    }

    /// @dev Settles a voter, or each voter.
    function settle(uint256 idSeed, uint256 voterSeed) external {
        if (ids.length == 0) return;
        uint256 id = _pick(idSeed);
        for (uint256 i; i < 4; ++i) {
            if (_picks(voterSeed, i)) _settle(id, voters[i]);
        }
    }

    /// @dev Has a voter, or each voter, claim what the challenge pays it, if anything.
    function claim(uint256 idSeed, uint256 voterSeed) external {
        if (ids.length == 0) return;
        uint256 id = _pick(idSeed);
        for (uint256 i; i < 4; ++i) {
            if (_picks(voterSeed, i)) _claim(id, voters[i]);
        }
    }

    /// @dev Moves time on a little, or to the next end of an open challenge's commit or reveal period.
    function advance(uint8 mode, uint256 secs) external {
        uint256 to = block.timestamp + bound(secs, 1, 30 minutes);
        if (mode % 3 != 0) {
            uint256 next = type(uint256).max;
            for (uint256 i; i < ids.length; ++i) {
                PriceVote.Challenge memory c = priceVote.challengeOf(ids[i]);
                uint256 end = mode % 3 == 1 ? c.commitEnds : c.revealEnds;
                if (c.status == PriceVote.Status.Open && end > block.timestamp && end < next) next = end;
            }
            if (next != type(uint256).max) to = next;
        }
        _warpTo(to);
    }

    function _warpTo(uint256 to) internal {
        vm.warp(to);
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
    }

    function _commit(uint256 id, address account, PriceVote.Answer chosen) internal {
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        if (c.status != PriceVote.Status.Open || block.timestamp >= c.commitEnds) return;
        if (priceVote.voteOf(id, account).counted != 0) return;
        if (staking.weightAt(account, c.snapshotBlock) == 0) return;
        (uint256 pending,) = staking.unstakes(account);
        if (staking.stakes(account) + pending <= staking.reserved(account)) return;
        intended[id][account] = chosen;
        PriceVote.Answer committed = chosen == PriceVote.Answer.None ? PriceVote.Answer.Inside : chosen;
        bytes32 commitment = priceVote.commitmentOf(id, account, committed, _salt(id, account));
        vm.prank(account);
        priceVote.commit(id, commitment);
    }

    function _reveal(uint256 id, address account) internal {
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        if (c.status != PriceVote.Status.Open || block.timestamp < c.commitEnds || block.timestamp >= c.revealEnds) {
            return;
        }
        PriceVote.Vote memory v = priceVote.voteOf(id, account);
        PriceVote.Answer chosen = intended[id][account];
        if (v.counted == 0 || v.answer != PriceVote.Answer.None || chosen == PriceVote.Answer.None) return;
        vm.prank(account);
        priceVote.reveal(id, chosen, _salt(id, account));
    }

    function _settle(uint256 id, address account) internal {
        if (!_ended(id)) return;
        PriceVote.Vote memory v = priceVote.voteOf(id, account);
        if (v.counted == 0 || v.settled) return;
        priceVote.settle(id, account);
    }

    function _claim(uint256 id, address account) internal {
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        PriceVote.Vote memory v = priceVote.voteOf(id, account);
        if (c.status != PriceVote.Status.Resolved || v.answer == PriceVote.Answer.None || !c.quorum) return;
        if (c.outcome == PriceVote.Outcome.Upheld && v.answer != PriceVote.Answer.Outside) return;
        if (c.outcome == PriceVote.Outcome.Rejected && v.answer != PriceVote.Answer.Inside) return;
        uint256 monkey = c.pool * v.counted / c.payoutWeight - v.claimedMonkey;
        uint256 usdc = c.forfeited * v.counted / c.payoutWeight - v.claimedUsdc;
        if (monkey == 0 && usdc == 0) return;
        vm.prank(account);
        priceVote.claim(id);
    }

    /// @dev One of the three latest challenges, by `idSeed`.
    function _pick(uint256 idSeed) internal view returns (uint256) {
        uint256 count = ids.length;
        uint256 back = idSeed % (count < 3 ? count : 3);
        return ids[count - 1 - back];
    }

    /// @dev Whether `voterSeed` picks voter `i`: one voter, or with `voterSeed % 5 == 4` each.
    function _picks(uint256 voterSeed, uint256 i) internal pure returns (bool) {
        uint256 pick = voterSeed % 5;
        return pick == 4 || pick == i;
    }

    function _ended(uint256 id) internal view returns (bool) {
        PriceVote.Status status = priceVote.challengeOf(id).status;
        return status == PriceVote.Status.Resolved || status == PriceVote.Status.Closed;
    }

    function _salt(uint256 id, address account) internal pure returns (bytes32) {
        return keccak256(abi.encode("salt", id, account));
    }
}

/// Price votes, whatever their order: this contract's reservation of each staker is exactly what its unsettled
/// commitments reserved, which covers the most each can lose; no challenge pays out more MONKEY than its pool or more
/// USDC than its bond forfeited, and one without quorum pays no voter and leaves none of its forfeit in the escrow;
/// the contract holds every pool's unclaimed MONKEY; and it holds a checkpoint exactly while a challenge of it is
/// open.
contract PriceVoteInvariantTest is PriceVoteTest {
    PriceVoteHandler internal handler;

    function setUp() public override {
        super.setUp();
        handler = new PriceVoteHandler(priceVote, vault, challenger, disputer, ENCLAVE_KEY, [ann, ben, cy, dee]);
        targetContract(address(handler));
    }

    function invariant_reservationsCoverEveryUnsettledVotersSlash() public view {
        uint256 count = handler.idCount();
        for (uint256 j; j < 4; ++j) {
            address account = handler.voter(j);
            uint256 reserved;
            uint256 slashable;
            for (uint256 i; i < count; ++i) {
                PriceVote.Vote memory v = priceVote.voteOf(handler.ids(i), account);
                if (v.counted == 0 || v.settled) continue;
                reserved += v.reserved;
                slashable += v.counted * SLASH_BPS / 10_000;
            }
            uint256 held = staking.reservations(address(priceVote), account);
            assertEq(held, reserved, "the reservation is what the unsettled commitments reserved");
            assertGe(held, slashable, "and covers the most they can lose");
        }
    }

    function invariant_payoutsNeverExceedThePoolOrTheForfeit() public view {
        uint256 count = handler.idCount();
        uint256 unclaimed;
        for (uint256 i; i < count; ++i) {
            uint256 id = handler.ids(i);
            PriceVote.Challenge memory c = priceVote.challengeOf(id);
            uint256 monkey;
            uint256 usdc;
            for (uint256 j; j < 4; ++j) {
                PriceVote.Vote memory v = priceVote.voteOf(id, handler.voter(j));
                monkey += v.claimedMonkey;
                usdc += v.claimedUsdc;
            }
            assertLe(monkey, c.pool);
            assertLe(usdc, c.forfeited);
            unclaimed += c.pool - monkey;
            (,, BondEscrow.Status status,,,, uint256 unpaid) = escrow.bonds(c.bondId);
            if (c.status == PriceVote.Status.Open) {
                assertEq(uint8(status), uint8(BondEscrow.Status.Open));
            } else if (c.status == PriceVote.Status.Resolved && !c.quorum) {
                assertEq(usdc, 0, "a vote without quorum pays no voter");
                assertEq(unpaid, 0, "its forfeit goes whole to the vault");
            } else {
                assertEq(uint8(status), uint8(BondEscrow.Status.Settled));
                assertEq(unpaid, c.forfeited - usdc, "the escrow keeps the forfeit not yet paid");
            }
        }
        assertEq(monkey.balanceOf(address(priceVote)), unclaimed, "the contract holds every pool's unclaimed MONKEY");
    }

    function invariant_aCheckpointIsHeldWhileAChallengeOfItIsOpen() public view {
        uint256 count = handler.idCount();
        for (uint256 i; i < count; ++i) {
            PriceVote.Challenge memory c = priceVote.challengeOf(handler.ids(i));
            uint256 expected = c.status == PriceVote.Status.Open ? 1 : 0;
            assertEq(holds.holdsOf(address(priceVote), c.checkpointSeq), expected);
        }
    }
}

