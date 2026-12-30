F=crates/agent-host/src/history/delete.rs
cp $F /tmp/orig-$$.rs
run() { cargo test --locked -p agent-host --test deleting --config profile.dev.package.agent-host.opt-level=0 2>&1 | grep -E "^error|panicked|FAILED|test result" | cut -c1-220; cp /tmp/orig-$$.rs $F; }
echo "== none"; cargo test --locked -p agent-host --test closing deleted --config profile.dev.package.agent-host.opt-level=0 2>&1 | grep -E "^error|panicked|^test " ; run
echo "== no secure_delete"; sed -i 's/"secure_delete", "ON"/"secure_delete", "OFF"/' $F; run
echo "== no empty log"; sed -i 's/if !self.empty_log()? {/if false {/' $F; run
echo "== no guard"; sed -i 's/SELECT RAISE(IGNORE)/SELECT 1/' $F; run
echo "== no begin_again"; sed -i 's/DELETE FROM deleted WHERE agent = OLD.agent AND/DELETE FROM deleted WHERE 0 AND/' $F; run
echo "== no recursion"; sed -i 's/SELECT forks.session FROM forks JOIN family ON forks.agent = ?1 AND/SELECT forks.session FROM forks JOIN family ON 0 AND/' $F; run
echo "== shared recordings go"; sed -i 's/if !is_named(&change, &path)? {/if true {/' $F; run
echo "== any session"; sed -i 's/WHERE agent = ? AND session = ?"#))/WHERE agent = ? AND session >= ?"#))/' $F; run
rm /tmp/orig-$$.rs
