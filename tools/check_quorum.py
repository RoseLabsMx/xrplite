"""Run isolated xrpld 3.5.0 eligibility logic against controlled quorum inputs."""
import hashlib
import subprocess
import struct
import sys
import tempfile
from pathlib import Path

source = Path(sys.argv[1]) / "src/xrpld/app/misc/detail/ValidatorList.cpp"
data = source.read_bytes()
if hashlib.sha256(data).hexdigest() != "1e6bb54aabbe4c1b70d4a3b14dc3c01463378eb0492f240630aaeac75bb5f4f3":
    raise ValueError("expected xrpld fc46e966 ValidatorList.cpp")
lines = data.decode().splitlines(keepends=True)
driver = r"""
#include <algorithm>
#include <cassert>
#include <cmath>
#include <iostream>
#include <limits>
#include <map>
#include <optional>
#include <set>
#include <vector>
#define XRPL_ASSERT(a,b) assert(a)
#define JLOG(x) if(false) std::cerr
using PublicKey = int;
using NodeID = int;
using namespace std;
enum class PublisherStatus { Available, Expired };
struct List { PublisherStatus status = PublisherStatus::Available; };
struct ValidatorList {
    optional<size_t> minimumQuorum_;
    map<int,List> publisherLists_;
    size_t listThreshold_ = 2;
    size_t calculateQuorum(size_t,size_t,size_t);
    set<int> trustedMasterKeys_, negativeUNL_;
    struct { int key=-1; bool revoked(int i){return i==key;} } validatorManifests_;
    int calcNodeID(int i){return i;}
    void update(map<int,int> keyListings_, set<int> seenValidators) {
        struct { set<int> added, removed; } trustChanges;
        set<int> ids;
        auto changingNodeIDs = [&]() -> set<int>& { return ids; };
""" + "".join(lines[1972:2004]) + """
        auto unlSize = trustedMasterKeys_.size();
        auto effectiveUnlSize = unlSize;
        effectiveUnlSize -= ranges::count_if(trustedMasterKeys_,
            [this](int k){return negativeUNL_.contains(k);});
        for (int k : trustedMasterKeys_) cout << k;
        cout << " E=" << effectiveUnlSize << " q="
             << calculateQuorum(unlSize,effectiveUnlSize,seenValidators.size()) << endl;
    }
};
""" + "".join(lines[1760:1851]) + """
int main(){
    ValidatorList v;
    for (size_t n=1;n<=2048;n++) for(size_t e=0;e<=n;e++){
        size_t q = v.calculateQuorum(n,e,0);
        assert(q==v.calculateQuorum(n,e,e));
        cout.put(char(q>>8)).put(char(q));
    }
    for(int i=0;i<3;i++) v.publisherLists_[i]={};
    map<int,int> counts={{0,2},{1,2},{2,2},{3,2},{4,2},{5,2},{6,1}};
    v.negativeUNL_={0};
    v.update(counts,{1,2,3,4});
    v.update(counts,{1});
    v.negativeUNL_.clear();
    v.update(counts,{});
    v.negativeUNL_={0};
    counts[3]--;
    v.update(counts,{});
    counts[3]++;
    v.validatorManifests_.key=4;
    v.update(counts,{});
    v.validatorManifests_.key=-1;
    v.publisherLists_[2].status=PublisherStatus::Expired;
    counts[3]--; counts[4]--; counts[5]--;
    v.update(counts,{});
    v.publisherLists_[1].status=PublisherStatus::Expired;
    assert(v.calculateQuorum(3,2,0)==numeric_limits<size_t>::max());
}
"""
with tempfile.TemporaryDirectory() as tmp:
    exe = Path(tmp) / "compare"
    subprocess.run(["c++", "-std=c++20", "-O2", "-x", "c++", "-", "-o", exe],
                   input=driver.encode(), check=True)
    run = subprocess.check_output([exe])
    end = 2048 * 2051
    digest = hashlib.sha256(run[:end]).hexdigest()
    if digest != "b6f3cc6332552b7395c87eccbd8496145eebc61f894923e2c48c8201246cb1cf":
        raise ValueError("reference size matrix changed")
    if run[end:].decode().splitlines() != [
        "012345 E=5 q=4", "012345 E=5 q=4", "012345 E=6 q=5",
        "01245 E=4 q=4", "01235 E=4 q=4", "012 E=2 q=2",
    ]:
        raise ValueError("reference roster transition changed")
    print(digest)
    print(run[end:].decode(), end="")
    mismatches = 0
    affected = set()
    results = struct.iter_unpack(">H", run[:end])
    for n in range(1, 2049):
        for e in range(n + 1):
            q, = next(results)
            exact = max((4 * e + 4) // 5, (3 * n + 4) // 5)
            if q != exact:
                assert q == exact + 1
                mismatches += 1
                affected.add(n)
    print(f"Rational calculation undercounts {mismatches} pairs across {len(affected)} sizes")
