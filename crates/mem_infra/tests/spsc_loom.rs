#![cfg(feature = "loom")]

use loom::thread;
use mem_infra::SpscRingBuffer;

#[test]
fn loom_spsc_single_push_pop_strict_fifo() {
    loom::model(|| {
         let (mut prod, mut cons) = SpscRingBuffer::<u64,
2>::new().split_owned();

         let p = thread::spawn(move || {
              for v in 1u64..=4 {
                  while prod.try_push(v).is_err() {
                      thread::yield_now();
                  }
              }
         });

         let c = thread::spawn(move || {
              for expected in 1u64..=4 {
                  let got = loop {
                      if let Some(v) = cons.try_pop() {
                            break v;
                        }
                        thread::yield_now();
                    };
                    assert_eq!(got, expected);
               }
        });

        p.join().unwrap();
        c.join().unwrap();
    });
}

#[test]
fn loom_spsc_batch_push_pop_wraparound_fifo() {
    loom::model(|| {
         let (mut prod, mut cons) = SpscRingBuffer::<u64,
4>::new().split_owned();

         let p = thread::spawn(move || {
              let input = [10u64, 20, 30, 40, 50];
              let mut idx = 0;
              while idx < input.len() {
                  let end = (idx + 3).min(input.len());
                  let written = prod.try_push_batch(&input[idx..end]);
                  if written == 0 {
                      thread::yield_now();
                  } else {
                      idx += written;
                  }
              }
         });

         let c = thread::spawn(move || {
              let expected = [10u64, 20, 30, 40, 50];
              let mut out = [0u64; 3];
              let mut received = 0;
              while received < expected.len() {
                  let n = cons.try_pop_batch(&mut out[..2]);
                  if n == 0 {
                      thread::yield_now();
                  } else {
                      for &val in &out[..n] {
                          assert_eq!(val, expected[received]);
                          received += 1;
                      }
                  }
              }
            });

            p.join().unwrap();
            c.join().unwrap();
     });
}
