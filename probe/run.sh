# run.sh NAME : builds the app's tests and runs those of the list's place. Ends with their result.
set -uo pipefail
mkdir -p out
./scripts/ci-build-scope.sh cargo test --workspace --lib --locked --no-run 2>&1 | tee out/build-$1.txt | grep -v "^ *Compiling" ; [ "${PIPESTATUS[0]}" = 0 ] || exit 1
e=$(sed -n 's|.*Executable unittests src/lib.rs (\(.*/flectar_mail-[0-9a-f]*\))$|\1|p' out/build-$1.txt | tail -1); echo "program: $e"; [ -x "$e" ] || exit 1
export CARGO_MANIFEST_DIR=$PWD
bad=0
for t in a_list_comes_back_to_the_rows_it_showed a_list_left_near_its_top_comes_to_rest the_list_comes_back_at_its_top a_hidden_window_comes_back_to_where_mail_was; do
  timeout 900 "$e" $t --nocapture --test-threads=1 > out/$t-$1.txt 2>&1; c=$?
  grep -q "^test result: ok. 1 passed" out/$t-$1.txt || { bad=1; [ $c = 0 ] && c="0 but not one passed test"; }
  echo "$1 $t: exit $c" | tee -a out/result-$1.txt; grep -E "^test |down, from|in the first group|panicked|test result" out/$t-$1.txt | cut -c1-220 | head -400
done
exit $bad
