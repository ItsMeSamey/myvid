#include "../ui/effect_retry.hpp"
#include <cassert>
#include <cstdio>
#include <initializer_list>
int main(){
 effect_retry::Gate gate;
 assert(gate.admits(10));gate.fail(10);
 assert(!gate.admits(10)&&!gate.admits(11)&&gate.admits(12));
 gate.success();assert(gate.admits(12));
 gate.fail(13);assert(!gate.admits(14)&&gate.admits(15));gate.fail(15);
 assert(gate.exhausted()&&!gate.admits(16)&&!gate.admits(1000000));
 for(auto upload:{16u,31u,65u}){
  gate.reset();assert(gate.admits(upload));gate.fail(upload);
  assert(!gate.admits(upload)&&gate.admits(upload+2));gate.fail(upload+2);
  assert(gate.exhausted());
 }
 gate.reset();assert(gate.admits(65));
 std::puts("EFFECT_RETRY_ADMISSION_PASS");
}
