use super::*;
use rustls::crypto::KeyExchangeAlgorithm;
use sha2::{Digest, Sha256};

/// RFC 7919 A.1's ffdhe2048, for NIST's vectors.
const FFDHE2048_HEX: &str = "ffffffffffffffffadf85458a2bb4a9aafdc5620273d3cf1d8b9c583ce2d3695a9e13641146433fbcc939dce249b3ef97d2fe363630c75d8f681b202aec4617ad3df1ed5d5fd65612433f51f5f066ed0856365553ded1af3b557135e7f57c935984f0c70e0e68b77e2a689daf3efe8721df158a136ade73530acca4f483a797abc0ab182b324fb61d108a94bb2c8e3fbb96adab760d7f4681d4f42a3de394df4ae56ede76372bb190b07a7c8ee0a6d709e02fce1cdf7e2ecc03404cd28342f619172fe9ce98583ff8e4f1232eef28183c3fe3b1b4c6fad733bb5fcbc2ec22005c58ef1837d1683b2c6f34a26c1b2effa886b423861285c97ffffffffffffffff";
const_monty_params!(Ffdhe2048, U2048, FFDHE2048_HEX);
static FFDHE2048_P: [u8; BYTES] = bytes(FFDHE2048_HEX);
static FFDHE2048: PinnedGroup<Ffdhe2048> = PinnedGroup::new("ffdhe2048", &FFDHE2048_P);

// Sina's group: a private key, its public key, the server's public key
// from a real handshake, and the shared secret, computed with Python. The
// last shared secret starts with a zero byte.
const SINA_VECTORS: [[&str; 4]; 3] = [
    [
        "4de5da1e2e9f2c3036ec8c05ded498e3cb148ff2be5f48b1221ad56a8b9e6388a09be139871a7a9406c2a418231503648f5dd9594f99cb44499a2bfb3d60aa2109291011ec7e36fc2f5c1e5a54b1df76978127fd4aa86458aad6d373bdbfc305641faad321c76e596c094c34f2e25ab897cfee71cf6d03a7fbe2f6b449acd9c42ed341200f1837896e1a687ef6ba8725745307988979a0761a549e7b5a160ce3e3592768ef39e1cc87c2c939724306cdb3088f1f7418bd4d992e09ec87bfa5629aa043ccf36a017a5f3c78bea7aff43ee62f3036b88b01dea9dc743d1bb3845e930e5e05a4ac3c7e9f8986378c8c359639a19a2597642480e4ac80e8220febc8",
        "936ce0685dbbc0c0895d212f4a3d7ba38ca8c100e3676a244a1854f4c7ad9c724153cfb974ad831618362b148a9c1cef411528b39d90c29c358ccc8302cb4fd0a9f91dfb5446b1839d5decaa9b1a2f384b7b2d05e30bebe883dbf4f67c7dabfce37dd2a461f02f7c05208f6092040a7334b69f3e9a72c382b943365c4638ed52edb44df10ac8f5f06edfa55fa700908d0cb13b37c927a1da201f2b39eedf4890d5e33a03061d451f13ea8717d9f4958bfacf6b7bc5488dd96706f159f37ef900f8767c04edb36dfc7b88786b6409287046cc0fa6ea103edfebb524e027a08edd7acab21349bf8fab55c3a9d47f00d63776df4235c06cd9a3bf9784c97acb00c9",
        "16790804f9e92fc479c93294f17359058d802e0449a01026c48b1d29c9407a535c6c85ba69f0ecdfdbc748c78225bdf4fabf0c28669beee675dce27fae1c1e1c49c688eb9732b4995524d48262dc092db7814eb6bf6a6a60585f263c11a464299f406810f6e52243c449f756ba116ee57cac56c42976bdb9fefc4e481a63c1237ac1b61b756d264e40f3d895adf6f09b04486293b6c3cd58ef4b649159d66f624b7810899c4b234ffb19a44af492a5d657c07b0ec8998a34d47cc8ba8de6e88120a338f5c0763be3bc2570b37815a03ed27a65002d1ee25a0190018b132008627c4741e02ef07d331ec8b2312f1dc3ba34a194162b9fd85d4dd4c507e0822f02",
        "04fe9a2fca5263fc48f0b9425cbd3714ca3a7a54d0e36fc8900a38f5f5bf56db81c69702d472b7879732ec7f338140a233b05b7104ef44661b499e1f8953cd5a0e91a4b79a54c8692081fdae4da496367ac57b99493889e626f73b20a980980c5450b8fb2b5ef6981af138db966184e079cfd69ad9c02d6e284b546d586e05d36ab51af9797520d0aa8637133c224c9cfe0ef5c16de5cd5793692643f7049ad73bca725ad120593b79c78fd95b730ee5f00128afae45b8fefcbc78b8fb0ace8d8e5b077f1544c93302858670bbcb14b07ec3f09a31bbeefe51f96765caa82474b3053cad639d26a0d9d237239cc0d22186ff87c933b037f639349722f7a92c3e",
    ],
    [
        "1636fdee6ee432923eb5157e6ccdf15ab78704c1c6f0846056be82c9014b8d6b256012318e0f271c377cb8efddd810d39e2f0d21e23a0e79b88338f41bae0a0f92c7846cd210982519ef8fdafdf93e29a2267f27d7c90a0f458d13ba249c217069e71e4aafcb65e9d82527b78a42df4c3648ffb69d87b95402e02032d527733ea1fef8ce2ac6e01398523d07fa01fd2fe0bde22bccd4c9d91e142dd66b8f04c2bc747c46a5f627d0226640b9266b3846929eb32f6d1fdad673eab48700f53a77bb619b5945ef9e812ccfd24d61a5aeb01d1fd211ee791e1a5f11120d7e7c750ddcaa51479ecac64478da833403b28981d106cfd15f82622b26685b5a450a646d",
        "508225642953b833cf3dac1b0538a42c003d47908415d736408dbe51defb6703e2927f535a310c8db56192e36532c916603dbff7932703166bc18b514d1e9c72ffbb26472b23bc052b2e14d336f9fd7a85a4d26fe4083a700aec74638bfc358140bdbe4feb627640adf31e8d98a342eb575422098a542e8e39c7adaf78a3db94bbaf43b2c896b759fedfe1a3f712880e2aecb8f58c26c2a969889769cd2eab361bc861211461643732fb4892018005bdfa588c2363a89c6a1c5eec10fefe0c8cc73de673c145b0f047cbfd670e525bc4c64bc0f9bdca55132c9a8e42f7c48133a606cbf57f535a55957e28171c3168f2a1db813ffbbba93007a622ccbcc0ed55",
        "16790804f9e92fc479c93294f17359058d802e0449a01026c48b1d29c9407a535c6c85ba69f0ecdfdbc748c78225bdf4fabf0c28669beee675dce27fae1c1e1c49c688eb9732b4995524d48262dc092db7814eb6bf6a6a60585f263c11a464299f406810f6e52243c449f756ba116ee57cac56c42976bdb9fefc4e481a63c1237ac1b61b756d264e40f3d895adf6f09b04486293b6c3cd58ef4b649159d66f624b7810899c4b234ffb19a44af492a5d657c07b0ec8998a34d47cc8ba8de6e88120a338f5c0763be3bc2570b37815a03ed27a65002d1ee25a0190018b132008627c4741e02ef07d331ec8b2312f1dc3ba34a194162b9fd85d4dd4c507e0822f02",
        "9a0651944e915fe2a5a91e9082e8056f1ccfc7bf7d498131d020e5b4ced81f41d4e6696a7eeda5466a545037d5c22b12b5f51a897edfa9951750ab44b648bed8cca5de5b4be45e9bc93ad1c7a63ded8b62c4afb7f70ff6245f6ff3449b5489d2663ba8590c5d057d0745e63d5c6532e019957e5d94d9f3d0589b49a30623c963a6ffb8cffc8a2ebe4a61154179d8a97066b55acdc0b35efef94b72b850833b23f40ba98db381283a4c108c399cf23aa6a7ebc53cdd234ad73374a9d843537a2e4ede1fe709feb01232c2e81732f9016fd9fc2ff2eb6d98caa3bbef508b7eb73eebdd2d740163187d44423b20d32cecb126d028b77acb3e7a50c2142212d12c40",
    ],
    [
        "0c8d2c7cbb6f2040a621f5028899d120bcb3ea40a3eae073cbd1a8ebc975558ddac25418f02c33b5aa54c8da9deec049e7104451657c24f8f44c383942151ca479f49f227c7812cf16822eec40f34066d0031bf0109504d0d0ac0cdb4bd449dc8b82681ea9e5cecec610de58532a527ab498c8dbc752541ce53f12c0484636e79a95d085c704cc276229c392357b75097b707bb36a1223c2874a7d8054acb6b03734ae3f577cebbac4e3a5205b86e20afbec409ef0d22eb8f4259df87f2e3519ed1539f5636e51c8f1850b7bc2e52577d7ef4aa7feff99318ddf84be7fbffe37bfdf7e324ddfc8fa515ccbf46f50daf5baf8093047310ecb0ac44aaf33339d72",
        "6e3a7acad981460552cfda4db6e7fb5151ad67f6522cf97493a4d8af3b65f252bb9ae4aee983fd37b1be201b7bcdfeda715fd6e2433c3cf412199e3079152770596cde79bdda0b5f1b14f45bd5018019f9b5f1c83dc39d155960dd6e59a322adcc1c06cb3fcc3b76dc0b5820b1dbc3ec0693b358dba3befbdda58be546f3030dfa19dbb5865eaecec41502756fa9d6cbfe4e3f2e604766a1e5dc8906fcd802ffba4e12492a59dbc41b2466cdc2f7520c7aa31efcf03cb2088f1b02a5b6e90d640e832a25ea73afa0becbafc2fdb545c2bf42f1a20a3e862bc5fdfab1c28840d8851a72dcd3a0297a6abb41caba3822bd0725b0cfd7135cda05ea2a1a7a1d60c2",
        "16790804f9e92fc479c93294f17359058d802e0449a01026c48b1d29c9407a535c6c85ba69f0ecdfdbc748c78225bdf4fabf0c28669beee675dce27fae1c1e1c49c688eb9732b4995524d48262dc092db7814eb6bf6a6a60585f263c11a464299f406810f6e52243c449f756ba116ee57cac56c42976bdb9fefc4e481a63c1237ac1b61b756d264e40f3d895adf6f09b04486293b6c3cd58ef4b649159d66f624b7810899c4b234ffb19a44af492a5d657c07b0ec8998a34d47cc8ba8de6e88120a338f5c0763be3bc2570b37815a03ed27a65002d1ee25a0190018b132008627c4741e02ef07d331ec8b2312f1dc3ba34a194162b9fd85d4dd4c507e0822f02",
        "00ea0dcc36b00709986067fb3b1a4d955f23ae97b035fb92eb601192778f9410bba0a4e2c0fefbfdb0855867f27261c8331f47f3022e187e15bcaab4a2f588f7578297c1cef67d16d4f27208d29794c3e6bdc1052d52156b8d476548445b134de5325d52238971d0957bea505ee3bb361b481d97091e9ecffb99fecd66264e97fb9a047a6eb330ab47c194f03975080fb4f27013d3acdbc99f6387b978e02faab239375f2089ebd707f90b756ed276075420484b156021736b8261f42320ee57081fe1db3d93fe44579bf41f1334729b033ae90032a81bc554579c3b7c3bc6dcae11b5f42f3a87c705ad5a7243b8d5e2bfcdce2a7633f9262ee1dea8106a2eab",
    ],
];

// NIST ACVP KAS-FFC-SSC (SP 800-56A r3) sample vectors for ffdhe2048,
// dhEphem, test group 1: our private key, the server's public key, our
// public key and the shared secret.
const ACVP_VECTORS: [[&str; 4]; 5] = [
    // tcId 1
    [
        "71380e69933d9b7f45f1ca918946ee38caf12dbaeae8ab169b205f2ebd9f438153791c5c768454bb280cd2cd9c73777947c951562e68529fd321c333c00055b0f5feffd1b0a0a2ccc513e9741332ce9a38e645019395164162467e41c080e599bd23f29df98ce5ba18858db705363a6a5a2f4ef77a205217546eaa29583531dadedcdd218729632c43a13540913fdfa108ca8f0cbbb0b958081b40ae20d6437193b87e210c8a2275a122e0eeb9e2b228ed16f069c5e590b7347312b285f8bbea7910e7b7eeef7202539467d769b4a832da593c254ecee9b440a3a82bf7f2ee44b6905cda7fdfd6e352a2d5acd3924618388040712d5bdbcbc5fe5a20048ef05c",
        "d15b2174dc6b2d45f0d5ef1de4d909749501870632f1d41b6a483a57033c37872bd58c47d8405883ea956737eaefffa366962a6082c72148a7ca521d9ebcb8f2e61b3ca1720e0b084c2931f061ebf61766471dc82018b1b1873f5ef9f14ba8665ac91eb1fcdf11a44425b3b4177f8ae4717a98e5b9d3f9570857a1d230c40eef15bd3e96f46830eeb995e6b814da23205dd6a1408ad4892610d260813a2b4b9ea38ce8f8250c5db37b2026375eda1a8cba439f63d96008f625b56d08275e6e773e9dee435b9d0a2e831d02cd03aa5d9ebaa7fc752c75b3179fa43d4ee89945dc2c44017c7c9abcd4a21003b982c4bd398d2c228e4689704518056625517b50ad",
        "0a528b4bc71fff42113f2f21bd2bbd17eb2b5f15b0a15eda4dbb7864429e9655cda4b256d1655e5cd60062c92097008c6d2a461fc71da3339dcb9b77d0f30b4fb44ceb48991c0a0aaf5331593bf404469411ce24eacdd12a9ad46a9d3170f1cc28c006bc4d7b18b1948b61c560c04aa1a6f71a726078bde16d4ab75c164a64f3a8018f204873ebb2f05b4319ab139e9e94b8ea12b7381847fc7af95e01403998f3001f716cc0c67d50972e8dc21fccb44ae6bbc09f6776d0555b84765feb903e52501e3de577c2532acf755dc85cbb2a38036feaa4fda04f5e38af55a02b4669273e5406fdfd6d7fc13195fcfcfde023dd9acc85f23b0cbe7d4b4cf489cbfd51",
        "5d52a8867a2b18fc492429e6b78a366e4a9acfc76cd500b92e993f1ebe29445f394f34e4893a1e39018624a5af0b27b665c5a8f1957e3043d33f13ddda808e8024e20dfdccfce80c9de65d5ca18c762828e3a9044e97bfa051007972ab2003c5ec00b7e6d29dea98e11e0e85405477cbbf9219c018bda9197657f139e75ba16a6c68bbfa654bc3d45b52ea06e7d65bcb6dcb35e6a05941938d0d195f4fd1c12bdc184c104bf97879a25b69847b973aad933588eba91e414a0ee5169259691cb3fe551fe8a748d3f93ed323d01888bca0c87aebd0e3bbb48f6836e46d5558f2889eaab86804c68c1509243c63a24ddeff0566ff726ad3385add44c811cb09b46f",
    ],
    // tcId 2
    [
        "6407ef037d243d3e8481205738651a09b6e382062ee72d50c9fd855afb39d5b04b60f290294f18931760f1b67894766ac14f4e0d6b33ad2765b20bb9b836e63f8d6d0d73ed2c396ff86885de95191c6bd892f763a1830cf0eafdc7048296cd323ce37d634bf5db8b180b2a5be27dd8257ac3ee7ec3f63e2b0fb4170b0244be7edc6b2012c85eebedf67ae796c111eb453ac5370e7eed16c07f5adb6493cc143540ab3c5832593de441d92bc81a482a2e2d95d035ba4ec67a4150879d766e459732663d6c5ea8c883cff7003535626babf46b911b1c722e0c7335618f3ee8dc848301edbe768791ec0e091bcdfefaf9aec8f8d6570284e4f8933e2ff2350a4857",
        "c02054ebf742f7594ebfc595b42ffee42da781dd7d9b1421cd435fd45c331a668dfd43a25a72ce00f5a07d13e66377745c881bf2132c6d44361d16ecc40473a6cd80af7b5e7d7c88c3eadbb190995fff5f5e4447ccf12da441f14128ca982fb32252891630d3110d01266892824c4b5bd8f3ff7ed575505738a9ef94432d9240dfd03061752412089ff7a0123ef7bd409b891b071e9f174ed5566768db726d44977cc6b43c5f19bbc834980848f2b000d45085a8f7ff8cedae0388a51bac03b7d54cbce4f2465e6d0af96bdce839bcb5c9b1803933e60d681d6f92dffcb231af56c8330a1df7a03453c01e3ecdee11ffcb6615f73d367f147e4d63aaf519f9e8",
        "07a27fe5965b31c650c4f5c5861053eb4e71cbd4d6765b0201206979bfd00b55ffd14ba7a0b5b1a0722cf48ba074c865067e4546c945ebcecac79855a6719acbc1352d36812af7fdf32af8a367415bd5ad0ac9507893750f9c69013430f9ae4ad11f6f7f1857f704f82702e11833860f7dca15c3db39e2be25a024ca3d391d88ab5e30aa7e7ace2c570e12178eefef83a493836b068348353406532e09fc0dfd594413b18c151fe5819d506d80c642f4fbadd90f122279cc1b313f7d0d954b6b148418559c629e5ad42a5feec6c90e5383ce8d5c5f766d48d1aed8d940f44af509e93ba93c926ce1f152a7b65645d0ec94815d12adefa7b17c2b007ce406d94e",
        "61d71798bc6a3a6cbf55e51091e776aac183a4817a6cc9a8b983244461f4ee4551d759746fbbaa4fdfdfe1c3ff6d25066fda80e3678242da06570ff6d331477fee6bef2420f6187e19d7a61c57d2fc37b018fb1ff9a0a59be4853b3d17d7c19b34fcde10fadaa382b1ff773abfdcf34c1bb54ee014c109013883eff7237edcc627771d451c7f9c79831a9ff3390b659976783fe9fa1eaec98a1f179ea9106bae98a48f851fdbcfa80155dee3845382ae6271bbb4c621c01ca842bd4384b121185a915ef2c793f829ecebea498a3b2d4c0390e1f386338049530b2e673b0da885f28d9c738151f8dc748f64acbd134f2e3a92df016fcd09024fc246280b317ffe",
    ],
    // tcId 3
    [
        "504c668a7f9d072270cecaf7bcce223cc9f64bc11feabd16f187d4fad2c44fdfd3b0dbb17ba0fca5013788e2daff4dcefbde0a8c00acfb54c767064adf223fb9458545693d4a13d3647f7908fa3fa1903631f9d180c2e889eb76cf0d8fca28bc95a69fdd184a83ebf0ab03d4764051ca0a787de7a844eac07c609c14b08c1f863250c10eca01282a07b2021786be3216274ede81fa99dfccdd7bdb6db172ed4b92e1604abd603fa0698657e14e26aea1b2e2304aa1acfd5e6a5ca0faaa98c0b47ddca8032d97a559fa3868f0d8c8b4332d991c8d030ff487fb78c29f35ab0d14c7ca0869c6e87527bd4ae333afc1373cb4e5410e52ca3bf36d7fa30f4a621ec1",
        "7f1d8bfd5f4f7070e5f3c1b912870be0bba928a1548a90bfacb6b3baaf8228722e097a042c4ad2c3b48184fbcb9f5bad153414b9e642805a0ad5b26724ed82c7d08f7da393bc03b6911d54052faf7946d8eb827c664aad2aa79d53c17eaec4cab06613ed795adc67208380c791f0eec2ce80efb76ac301767278f25a8f05a6843b3b888a52f0c9b4a8e83522794967fa2f909ed28b031236ea46f273b03ccc40a6ed7c1d46581754fe2e366bfb91d1154734064be368b20e29ca5a9f55b64a49537efc1ee1839c1a613a1e928644d7f3e642235426782e082c6eec556a4b09de783bdefa1940565eafe4695f1892e4e6606c6e20919ff506dc6156db823240e6",
        "beb3fb586f467c4f15d78cc0b5971737d9c041ae2c1d66741e178d8a5a819146706978007b4bc51446e1a0be7f8a4bb513ab447ffb30cfa7e4b0e99428f402661791170669f02ebfed989abfca4bd4db67bcf511a672b6c56fd41c48ede4c1020d2fa45af8711f6e2f9599d0a7f84cc0a40d791a8b3cf5a568fb7a0987f81455e96ee9bed8c145624ed0082a8e398ec9d24c4d45881e635855c91947dbc7eae73021885f88d6c50250fe487d7e2e3057f59ccc7081ea80b245b2525b80bb8926bdb10b698731fb73a88b48cd2b8cfe73860de7186a01b21a01a6bfc768864448c32509ade57d8aff54146cc7399c4982bf5e270fbc0790022d3d2c89b1597af8",
        "42cccb0f31c7a7573f446c0c2adbfa0f259ccf656129ae0945f8bc5b722379f9d986b0d949290cd0deb26e6dbeaaa85a64865e571ddc4d3ef91663c612ee6cba97a2edb66ca2d49a7519f57bf6f8e1cc0a0fad51379c9da3f6bcdc5dc3655cc57e4067ce7d890ceabb33a4e023ab99a3be19e0561c8dc7b684fc875ebf8320c55ac960a1764d31394536154ae9f10f2860778e85c73bffdeadd4f7b2cdb162de1f2fe9cf5ff7237bd1285e10f8793b57b9d28295740b2b67c31c8f168d39fe5de97ff682632e7941fce24ca30a366ea498fdebbc16e4ee4aa844babb0aa16a1b5838f64531efdc84afa8b061b6d06044202f24e6da85435d0f409c8fac9847bc",
    ],
    // tcId 4
    [
        "28cc6884030c05b968c3a6121e5ad35ff982baf69afde03556660443b9aa1cb56abcea2d6bcf07e5cfc2e2833dd7ff0909b96e68b7665eb6fa48359f271859968782af4d146592eb3fbb3fd7364dd08b567038363380e6c1494d2e9c16e6092568e6dd1eb90aee25eb344d6678c77c034e73b339a56cec2c7defe208a4030b559d3b76e2b40d4f59df65a89b56b94bdbc2cf6668ab68f7b7e707c45ee2c1479c709eb59507ed2065952f6362023f417506735b19d2a7d1ca7c9b73a733ee4237359ad6c2f49b42e5f5e04ae1d65190bb2d476cbb3cbf2bc8e39c47daca7ee9421a4d41ba1f3ad443034958cba21555aacfb65073132590a8e8a8d0b9e5c8fe63",
        "494d8047e968aa62f091f217c81acebf92acdf05a5dc352b56865e8f26601b1d0d3351ab0a089bff4dab7c9a0cf54d67a0f99363f45c8065e24384c2bb7dad31dcfd977844f9b0b0a939906c1d0f56cc3672e787bc30dfe178f9f33da72b3f7f1cae16988bc7639e248a62f3e55706d0963f95e15f02a81e40e45846e987270736365931e736fd3b653bcab8a2e11b2961de20943e0edeeabf8a711e79843dfa566fd7b788f1d0dfb88b4f84f4a0777030e5cc080a439844ac78744baaced5bc05e1590b581ad773d55d5050b9820cdf61c5bfaa4709afddfac32794bfdde4ffa69b4879ad9d5c31695498d8a45288ecbf4b5c6f7b453304460e0d495029fef0",
        "076cd35b13fef6ed57bf7510b2d291c3ef8d63410bc0f19fcecffce9db13642340eed6d27fed184709523366db0ba9ab1e9d41b61d12a3ae9c618a0579fe5a9106c4e31b716455e05cf5e5f575e1030c01c99b401a8d4bb4d8c2cab53ecdaa6395abf7a81342063a4538fc1da351889e87e95cd33298741379450d386f8cc10a2c79a4bb2c900c704a6314bc9bcbd350ee051c0da2ae93dfd1d9997f3b63640afbfc401514e6ec3bf5dcd3b6ac991869f56d8a24a0d2d96f131bf494763b29fbfab516e596053e18e0c4a725f8bcb25af3fdd5f8860c9fd5510dc0ae15d982514bf04725c7ab86135ff077cd641c78cf04ca3f7730808533437bd56e8afdaf7d",
        "a2b178a08aeb63249dfa7538d26fad4c2a8dddb89d0d83286748f240ba04f9a1542049f4b625ed7c5db9023bcb57e5b8a7f6dba297ab0468412b99d5cbd0f8a934a945a6ab24b64aed66caed516596ee1bb75972c8ada35ee868a9507ff7f75457b99af2361387f80dad53c5774dffa7d0171c502d37a85d5538048ff10d93dcf9bba47a3ae1cbc9a85880c2e0f5100764384e3b51a99664cbb0f5ff0410b940eafd7ae9f6723103e889f2c366bec3aae6e3f3a836da6d756759443109c0d3d472356795347b305b421c19b6ddd81ae5466bf05055a8a5a88042f53dc7663ef1031e5804505163051fb39b1905d21dcff147405d6513d9758bf56539aafb4979",
    ],
    // tcId 5
    [
        "61286a0c6cc9cff29ec8f8d800df77c110fd99481680b633cf2ecc187eb9500caaa9dad3393a96a9bc99cee80f93340758031a3b1c2c9c367fc509236a5953ee9af680e1a1c6a23be760d629e4119e13e675a93be3e00ea18f2fe1ea9ebfcaa1116d98d286de8ee0641d454d941c1dce4b90af525862f3d484759a152f60b4c6e76fc3b6918f0000e57210fa0451d002d7ecf44a3ba24ecabb272d125fceedadb736abfbec18ef3ae417a38c61b9fabc84ea24f14d4413aa9b493e52de564f923fa834d232e241108f7b8a5c251bd5df6a8021fb205cae59afa49642292041a9cac9fc9c261a576753b64506b0acb3b12899ec82cdfe6dcc4f042ffce41d2b90",
        "212b988cf17e3bc4a163650a15a3c4ff61fdc8915da6fb8e5cbf30b27bc9c76ec46cff6deba2866d1e7c90547d370e7f3110b7bd7c69d574f0ee51ade93e6bd49a473599681b47c6e9c42fec0317d6d1b0e0e294aad108314f5789d7c38b87c368a4d3af670700d7324bd7fc49019769ff18b89f19f6f4b05c7256bb3241a1b26b51455d235ccb475413eb4cd81cd273406ff6f995ed51378ad0440dc48337dac73dfb0195683da3ccb8cccf0c92968985d6d23587cbfcdc375d2e46497ab135d3663c66c62e832a111a7559fd60a118a1360941c47d2d870d73873a12ace33cec82f6a359076cdff65dd715b77d21e55a8f73da8d8fbcd634b6d24c82c8cd2d",
        "2569c091fe2879bc7fa36160c091e270e9157f4b7e47a60f85ba7b7bb20f69b5f52651e2c2d6c2cd5d21025b25aa38f23344b80e92b3f7b1fec57a256618f252d890636648fdff9feadd4843a1c2f2ea237aa42e7bd9d4171e6b00b0c2c54b1fb343980757259d8a8028c717900af7c11d807238eba654c0d6b62f4e22e47718cb277b378a4c82ebc9ef737568fe145bf35f2686f5ee5752cf92ca193f943dbcdf3a925cfb31220d5699a32c345087fdbda1449ca224fa77f94623dddaaa522cfacd2536206c10bc67815132a6aa979c26ebec8b1ba1f22f8a548642896c2d9bdd591129e0ec4f9dac7e240d3aebc2ef9488e402fa9b9a8497c16801192a57e4",
        "997af417b23db2c3ba299586e55a3642b832d40f33bf59c1a991fb7f744d15ca3bd8cdae41910bec89a8bcbe446a9fc7aac3fdc34f336781478e6d327860de8beaefd6a879eb53857f9109a6db6101dd361d6e496cd1e4d9e8c38b9b5159763fe09d66183031afbbf7d273eaf1375b127b94447f0f3e6e2a61e3dedcda6457d6c29729fca9f80a334014e4ed6d980059d2679e6424da684ae96835406e81274b3dd443fd7669005030407215e0608eb5dff3c685396feba5584bc234b5e2d9e836327260b6bdbeaab1aae1c489f5d9b30d526132b9cdf6ca92ea8ef4698080c97c4b3d769a9e566470cf8d850ebcaef2ec660bfc8adbb74960d9900f8c60c53c",
    ],
];

/// Runs one exchange of `group` with private key `x` against `peer`: our
/// public key, and the shared secret as TLS 1.3 and TLS 1.2 take it.
fn exchange<M: ConstMontyParams<LIMBS> + Send + Sync + 'static>(
    group: &PinnedGroup<M>,
    x: &str,
    peer: &[u8],
) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let x = Zeroizing::new(U2048::from_be_hex(x));
    let public = group.exchange(x.clone()).pub_key().to_vec();
    let padded = group
        .exchange(x.clone())
        .complete(peer)
        .unwrap()
        .secret_bytes()
        .to_vec();
    let stripped = group
        .exchange(x)
        .complete_for_tls_version(peer, &rustls::version::TLS12)
        .unwrap()
        .secret_bytes()
        .to_vec();
    (public, padded, stripped)
}

#[test]
fn nists_vectors_agree() {
    for [x, server, ours, z] in ACVP_VECTORS {
        let (public, padded, stripped) = exchange(&FFDHE2048, x, &bytes(server));
        assert_eq!(public, bytes(ours));
        assert_eq!(padded, bytes(z));
        let start = padded.iter().position(|byte| *byte != 0).unwrap();
        assert_eq!(stripped, padded[start..]);
    }
}

#[test]
fn sinas_group_agrees_and_tls12_strips_leading_zeros() {
    for [x, ours, server, z] in SINA_VECTORS {
        let (public, padded, stripped) = exchange(&SINA, x, &bytes(server));
        assert_eq!(public, bytes(ours));
        assert_eq!(padded, bytes(z));
        assert_eq!(padded.len(), BYTES);
        let start = padded.iter().position(|byte| *byte != 0).unwrap();
        assert_eq!(stripped, padded[start..]);
    }
    // The last vector's secret starts with a zero byte (RFC 5246 8.1.2).
    let [x, _, server, _] = SINA_VECTORS[2];
    let (_, padded, stripped) = exchange(&SINA, x, &bytes(server));
    assert_eq!(padded[0], 0);
    assert_eq!(stripped.len(), BYTES - 1);
    // Leading zeros in the server's key change nothing.
    let mut longer = vec![0, 0];
    longer.extend_from_slice(&bytes(server));
    assert_eq!(exchange(&SINA, x, &longer).1, padded);
}

#[test]
fn sinas_group_is_the_one_checked() {
    assert_eq!(
        format!("{:x}", Sha256::digest(SINA_P)),
        "d97428727b9af2146fcd47b383e010ec2a0601268d3075fcd9d4ce868f9c3e24"
    );
    assert_ne!(SINA_P[0], 0);
    assert_eq!(
        PinnedGroup::<SinaModulus>::modulus().to_be_bytes().as_ref(),
        SINA_P
    );
    assert_eq!(
        PinnedGroup::<SinaModulus>::modulus().bit_width_vartime(),
        2048
    );
    let group = SINA.ffdhe_group().unwrap();
    assert_eq!((group.p, group.g), (&SINA_P[..], &[2u8][..]));
    assert_eq!(
        FFDHE2048.ffdhe_group().unwrap().p,
        rustls::ffdhe_groups::FFDHE2048.p
    );
}

#[test]
fn bad_server_keys_are_refused() {
    let p = U2048::from_be_hex(SINA_P_HEX);
    let encode = |value: U2048| value.to_be_bytes().as_ref().to_vec();
    let mut too_long = vec![1];
    too_long.extend_from_slice(&[0; BYTES]);
    for bad in [
        Vec::new(),
        vec![0],
        vec![1],
        encode(U2048::ZERO),
        encode(U2048::ONE),
        encode(p.wrapping_sub(&U2048::ONE)),
        encode(p),
        encode(p.wrapping_add(&U2048::ONE)),
        vec![0xff; BYTES],
        too_long,
    ] {
        let exchange = SINA.start().unwrap();
        assert_eq!(
            exchange.complete(&bad).err(),
            Some(rustls::Error::PeerMisbehaved(
                PeerMisbehaved::InvalidKeyShare
            )),
            "{bad:02x?}"
        );
    }
    // The smallest and largest keys allowed.
    for good in [vec![2], encode(p.wrapping_sub(&U2048::from_u8(2)))] {
        SINA.start().unwrap().complete(&good).unwrap();
    }
}

#[test]
fn a_shared_secret_of_one_is_refused() {
    // 4 is a square, so 4^q = 1 (mod p) for the safe prime p = 2q + 1. No
    // private key the group draws is q, so only this reaches the check.
    let exchange = SINA.exchange(Zeroizing::new(PinnedGroup::<SinaModulus>::q()));
    assert_eq!(
        exchange.complete(&[4]).err(),
        Some(rustls::Error::PeerMisbehaved(
            PeerMisbehaved::InvalidKeyShare
        ))
    );
}

#[test]
fn private_keys_are_fresh_and_in_range() {
    let q = PinnedGroup::<SinaModulus>::q();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..64 {
        let x = SINA.private_key().unwrap();
        assert!(bool::from(x.is_nonzero()));
        assert!(x.cmp_vartime(&q).is_lt());
        assert!(seen.insert(x.to_be_bytes().as_ref().to_vec()));
    }
    // Public keys are |p| bytes long and differ each time.
    let first = SINA.start().unwrap();
    let second = SINA.start().unwrap();
    assert_eq!(first.pub_key().len(), BYTES);
    assert_ne!(first.pub_key(), second.pub_key());
}

#[test]
fn groups_are_dhe_and_never_offered() {
    for group in GROUPS {
        assert_eq!(
            group.name().key_exchange_algorithm(),
            KeyExchangeAlgorithm::DHE
        );
        assert!(!group.usable_for_version(ProtocolVersion::TLSv1_2));
        assert!(!group.usable_for_version(ProtocolVersion::TLSv1_3));
    }
}

#[test]
fn dhe_comes_after_everything_else() {
    let base = rustls::crypto::ring::default_provider();
    let provider = with_dhe(&base);
    let count = base.cipher_suites.len();
    let suites: Vec<CipherSuite> = provider.cipher_suites.iter().map(|s| s.suite()).collect();
    let before: Vec<CipherSuite> = base.cipher_suites.iter().map(|s| s.suite()).collect();
    assert_eq!(suites[..count], before[..]);
    assert_eq!(
        suites[count..],
        [
            CipherSuite::TLS_DHE_RSA_WITH_AES_256_GCM_SHA384,
            CipherSuite::TLS_DHE_RSA_WITH_AES_128_GCM_SHA256,
        ]
    );
    assert_eq!(
        provider.kx_groups.len(),
        base.kx_groups.len() + GROUPS.len()
    );
    for (ours, theirs) in provider.kx_groups.iter().zip(&base.kx_groups) {
        assert_eq!(ours.name(), theirs.name());
    }
    for suite in &provider.cipher_suites[count..] {
        let SupportedCipherSuite::Tls12(suite) = suite else {
            panic!("a DHE suite is TLS 1.2");
        };
        assert_eq!(suite.kx, KeyExchangeAlgorithm::DHE);
        assert!(is_dhe(SupportedCipherSuite::Tls12(suite)));
    }
    let probe = only_dhe(&base);
    assert_eq!(probe.cipher_suites.len(), 2);
    assert!(probe.cipher_suites.iter().all(|suite| is_dhe(*suite)));
    assert!(!is_dhe(base.cipher_suites[0]));
}

/// What one key exchange costs the client: a private key, its public key and
/// the shared secret, two 2048-bit exponentiations. Run with --ignored, in an
/// optimized build to see what a release costs.
#[test]
#[ignore = "a measurement"]
fn key_exchange_cost() {
    let server = SINA.start().unwrap();
    let rounds = 20;
    let started = std::time::Instant::now();
    for _ in 0..rounds {
        let client = SINA.start().unwrap();
        client.complete(server.pub_key()).unwrap();
    }
    let each = started.elapsed() / rounds;
    eprintln!("one DHE key exchange (client side): {each:?}");
}

/// Handshakes with servers in this process that offer DHE as Sina's do.
mod handshakes {
    use super::*;
    use crate::error::CoreError;
    use crate::models::DheServer;
    use crate::net::tls::{KeyExchangeFailure, connector, handshake, handshake_error, provider};
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::mpsc;

    const LEAF: &str = include_str!("../../../tests/fixtures/tls/inspected-server.pem");
    const KEY: &str = include_str!("../../../tests/fixtures/tls/server-key.pem");
    const ROOT: &str = include_str!("../../../tests/fixtures/tls/inspection-ca.pem");
    const HOST: &str = "localhost";

    fn dhe_only(group: &'static dyn SupportedKxGroup) -> CryptoProvider {
        CryptoProvider {
            cipher_suites: SUITES.to_vec(),
            kx_groups: vec![group],
            ..rustls::crypto::ring::default_provider()
        }
    }

    /// Serve the localhost certificate with `provider` on a local port. Each
    /// connection's bytes, read to its end after a handshake that succeeded,
    /// come on the channel.
    async fn serve(provider: CryptoProvider) -> (u16, mpsc::UnboundedReceiver<Vec<u8>>) {
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(LEAF.as_bytes()).unwrap()],
                PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap(),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sent, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    continue;
                };
                let mut bytes = Vec::new();
                let _ = tls.read_to_end(&mut bytes).await;
                let _ = sent.send(bytes);
            }
        });
        (port, received)
    }

    async fn connect(
        pem: &str,
        port: u16,
        allowed: &[DheServer],
    ) -> Result<tokio_rustls::client::TlsStream<TcpStream>, CoreError> {
        let connector = connector(pem, &[], allowed, HOST, port)?;
        let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        handshake(&connector, tcp, HOST)
            .await
            .map_err(|error| handshake_error("IMAP", HOST, port, &error))
    }

    fn allowed(port: u16) -> [DheServer; 1] {
        [DheServer {
            host: HOST.into(),
            port,
        }]
    }

    fn failure(error: &CoreError) -> KeyExchangeFailure {
        match error {
            CoreError::KeyExchange(mismatch) => mismatch.failure,
            error => panic!("{error}"),
        }
    }

    async fn next(received: &mut mpsc::UnboundedReceiver<Vec<u8>>) -> Vec<u8> {
        tokio::time::timeout(Duration::from_secs(10), received.recv())
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn a_server_offering_only_dhe_needs_allowing() {
        let (port, mut received) = serve(dhe_only(&SINA)).await;
        let refused = connect(ROOT, port, &[]).await.unwrap_err();
        assert_eq!(failure(&refused), KeyExchangeFailure::NoneInCommon);
        assert!(
            refused
                .to_string()
                .contains("saving the account's settings"),
            "{refused}"
        );
        // A probe finds DHE and sends nothing over the connection.
        let found = crate::net::tls::probe_key_exchange(HOST, port, connect(ROOT, port, &[]))
            .await
            .unwrap_err();
        assert_eq!(failure(&found), KeyExchangeFailure::DheAvailable);
        assert!(found.to_string().contains("DHE key exchange"), "{found}");
        assert_eq!(next(&mut received).await, b"");
        // Allowed, the connection carries mail.
        let mut tls = connect(ROOT, port, &allowed(port)).await.unwrap();
        let suite = tls.get_ref().1.negotiated_cipher_suite().unwrap();
        assert!(is_dhe(suite), "{suite:?}");
        tls.write_all(b"a1 NOOP\r\n").await.unwrap();
        tls.shutdown().await.unwrap();
        assert_eq!(next(&mut received).await, b"a1 NOOP\r\n");
        // Another port of the server isn't allowed.
        let other = allowed(port.wrapping_add(1));
        let refused = connect(ROOT, port, &other).await.unwrap_err();
        assert_eq!(failure(&refused), KeyExchangeFailure::NoneInCommon);
    }

    #[tokio::test]
    async fn a_probe_checks_the_certificate() {
        let (port, _received) = serve(dhe_only(&SINA)).await;
        let error = crate::net::tls::probe_key_exchange(HOST, port, connect("", port, &[]))
            .await
            .unwrap_err();
        assert!(matches!(error, CoreError::Tls(_)), "{error}");
    }

    #[tokio::test]
    async fn ecdhe_wins_where_the_server_offers_it() {
        let server = with_dhe(&rustls::crypto::ring::default_provider());
        let (port, _received) = serve(server).await;
        let tls = connect(ROOT, port, &allowed(port)).await.unwrap();
        let suite = tls.get_ref().1.negotiated_cipher_suite().unwrap();
        assert!(!is_dhe(suite), "{suite:?}");
    }

    #[tokio::test]
    async fn other_parameters_are_refused() {
        let (port, _received) = serve(dhe_only(&FFDHE2048)).await;
        let probed = crate::net::tls::probe_key_exchange(HOST, port, connect(ROOT, port, &[]))
            .await
            .unwrap_err();
        assert_eq!(failure(&probed), KeyExchangeFailure::DheUnchecked);
        let changed = connect(ROOT, port, &allowed(port)).await.unwrap_err();
        assert_eq!(failure(&changed), KeyExchangeFailure::DheChanged);
        assert!(
            changed.to_string().contains("now uses parameters"),
            "{changed}"
        );
    }

    /// Sina's group, with a server key the client must refuse.
    #[derive(Debug)]
    struct BadKey(&'static [u8]);

    impl SupportedKxGroup for BadKey {
        fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
            Ok(Box::new(BadExchange(self.0)))
        }

        fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
            SINA.ffdhe_group()
        }

        fn name(&self) -> NamedGroup {
            NamedGroup::from(PRIVATE_USE)
        }
    }

    struct BadExchange(&'static [u8]);

    impl ActiveKeyExchange for BadExchange {
        fn complete(self: Box<Self>, _peer: &[u8]) -> Result<SharedSecret, rustls::Error> {
            Err(rustls::Error::General("never reached".into()))
        }

        fn pub_key(&self) -> &[u8] {
            self.0
        }

        fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
            SINA.ffdhe_group()
        }

        fn group(&self) -> NamedGroup {
            NamedGroup::from(PRIVATE_USE)
        }
    }

    static ONE: [u8; 1] = [1];
    static P_MINUS_ONE: LazyLock<[u8; BYTES]> = LazyLock::new(|| {
        let mut key = SINA_P;
        key[BYTES - 1] -= 1;
        key
    });

    #[tokio::test]
    async fn bad_server_keys_end_the_handshake() {
        static P_MINUS_ONE_KEY: LazyLock<BadKey> = LazyLock::new(|| BadKey(&*P_MINUS_ONE));
        static ONE_KEY: BadKey = BadKey(&ONE);
        for key in [&*P_MINUS_ONE_KEY, &ONE_KEY] {
            let (port, _received) = serve(dhe_only(key)).await;
            let connector = connector(ROOT, &[], &allowed(port), HOST, port).unwrap();
            let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let error = handshake(&connector, tcp, HOST).await.unwrap_err();
            let error = error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>());
            assert_eq!(
                error,
                Some(&rustls::Error::PeerMisbehaved(
                    PeerMisbehaved::InvalidKeyShare
                ))
            );
        }
    }

    /// What a connector's ClientHello offers.
    struct Hello {
        suites: Vec<CipherSuite>,
        groups: Vec<NamedGroup>,
        /// The extensions, as their types and contents, in order.
        extensions: Vec<(u16, Vec<u8>)>,
    }

    /// The ClientHello a connector sends.
    fn client_hello(connector: &tokio_rustls::TlsConnector) -> Hello {
        let name = rustls::pki_types::ServerName::try_from(HOST).unwrap();
        let mut client = rustls::ClientConnection::new(connector.config().clone(), name).unwrap();
        let mut bytes = Vec::new();
        client.write_tls(&mut bytes).unwrap();
        let mut acceptor = rustls::server::Acceptor::default();
        acceptor.read_tls(&mut bytes.as_slice()).unwrap();
        let accepted = acceptor
            .accept()
            .map_err(|(error, _)| error)
            .unwrap()
            .unwrap();
        let hello = accepted.client_hello();
        Hello {
            suites: hello.cipher_suites().to_vec(),
            groups: hello.named_groups().unwrap().to_vec(),
            extensions: extensions(&bytes),
        }
    }

    /// The extensions of the ClientHello in the TLS record `bytes` (RFC 5246
    /// 7.4.1.2).
    fn extensions(bytes: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let u16_at = |at: usize| u16::from_be_bytes([bytes[at], bytes[at + 1]]);
        // The record header (5 bytes), the handshake header (4), the
        // version (2) and the random (32).
        assert_eq!(bytes[5], 1, "a ClientHello");
        let mut at = 5 + 4 + 2 + 32;
        at += 1 + usize::from(bytes[at]);
        at += 2 + usize::from(u16_at(at));
        at += 1 + usize::from(bytes[at]);
        let end = at + 2 + usize::from(u16_at(at));
        at += 2;
        let mut extensions = Vec::new();
        while at < end {
            let length = usize::from(u16_at(at + 2));
            extensions.push((u16_at(at), bytes[at + 4..at + 4 + length].to_vec()));
            at += 4 + length;
        }
        assert_eq!(at, end);
        extensions
    }

    impl Hello {
        /// The versions its supported_versions extension lists (RFC 8446
        /// 4.2.1).
        fn versions(&self) -> Vec<u16> {
            let (_, list) = self
                .extensions
                .iter()
                .find(|(kind, _)| *kind == 0x002b)
                .expect("supported_versions");
            assert_eq!(usize::from(list[0]), list.len() - 1);
            list[1..]
                .chunks(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect()
        }

        /// Whether it sends key shares, as only for TLS 1.3 (RFC 8446 4.2.8).
        fn shares_keys(&self) -> bool {
            self.extensions.iter().any(|(kind, _)| *kind == 0x0033)
        }
    }

    const TLS12: u16 = 0x0303;
    const TLS13: u16 = 0x0304;

    #[test]
    fn dhe_is_offered_only_to_allowed_servers_and_last() {
        let _ = provider();
        let standard = client_hello(&connector("", &[], &[], HOST, 993).unwrap());
        assert!(
            !standard
                .suites
                .iter()
                .any(|suite| SUITES.iter().any(|ours| ours.suite() == *suite))
        );
        let mut allowed = client_hello(&connector("", &[], &allowed(993), HOST, 993).unwrap());
        // rustls ends the list with the renegotiation signal (RFC 5746).
        allowed
            .suites
            .retain(|suite| *suite != CipherSuite::TLS_EMPTY_RENEGOTIATION_INFO_SCSV);
        assert_eq!(
            allowed.suites[allowed.suites.len() - 2..],
            [
                CipherSuite::TLS_DHE_RSA_WITH_AES_256_GCM_SHA384,
                CipherSuite::TLS_DHE_RSA_WITH_AES_128_GCM_SHA256,
            ]
        );
        // TLS 1.3 stays offered.
        assert_eq!(allowed.versions(), [TLS13, TLS12]);
        assert!(allowed.shares_keys());
        // No FFDHE group is named (RFC 7919 groups and the private-use code
        // alike), so no server is asked to use one.
        assert_eq!(allowed.groups, standard.groups);
        assert!(
            allowed
                .groups
                .iter()
                .all(|group| group.key_exchange_algorithm() == KeyExchangeAlgorithm::ECDHE)
        );
    }

    #[tokio::test]
    async fn a_probe_offers_only_dhe_in_tls12() {
        let _ = provider();
        let mut probe = crate::net::tls::probe_key_exchange(HOST, 993, async {
            client_hello(&connector("", &[], &[], HOST, 993).unwrap())
        })
        .await;
        probe
            .suites
            .retain(|suite| *suite != CipherSuite::TLS_EMPTY_RENEGOTIATION_INFO_SCSV);
        assert_eq!(
            probe.suites,
            [
                CipherSuite::TLS_DHE_RSA_WITH_AES_256_GCM_SHA384,
                CipherSuite::TLS_DHE_RSA_WITH_AES_128_GCM_SHA256,
            ]
        );
        // TLS 1.2 alone, with no key shares.
        assert_eq!(probe.versions(), [TLS12]);
        assert!(!probe.shares_keys());
        // A ClientHello with an empty supported_groups would be malformed
        // (RFC 8422 5.1.1), so the ECDHE groups stay named.
        assert!(!probe.groups.is_empty());
    }

    /// Connect to the server on `port` as the account's server `name`, with
    /// the certificates `exceptions` accept and the servers `allowed` allow
    /// DHE.
    async fn connect_as(
        name: &str,
        port: u16,
        exceptions: &[crate::models::CertificateException],
        allowed: &[DheServer],
    ) -> Result<(), CoreError> {
        let connector = connector(ROOT, exceptions, allowed, name, port)?;
        let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        handshake(&connector, tcp, name)
            .await
            .map(drop)
            .map_err(|error| handshake_error("IMAP", name, port, &error))
    }

    #[tokio::test]
    async fn a_certificate_for_other_names_still_fails() {
        const NAME: &str = "imap.school.example";
        let (port, _received) = serve(dhe_only(&SINA)).await;
        let entry = [DheServer {
            host: NAME.into(),
            port,
        }];
        let name_mismatch = |result: Result<(), CoreError>| match result {
            Err(CoreError::CertificateNameMismatch(mismatch)) => *mismatch,
            Err(error) => panic!("{error}"),
            Ok(()) => panic!("connected"),
        };
        // With an entry, and in a probe.
        name_mismatch(connect_as(NAME, port, &[], &entry).await);
        let probed =
            crate::net::tls::probe_key_exchange(NAME, port, connect_as(NAME, port, &[], &[])).await;
        let mismatch = name_mismatch(probed);
        // Setting up the account shows the certificate, which only the probe
        // got to see.
        let checked = connect_as(NAME, port, &[], &[]).await;
        assert!(matches!(&checked, Err(CoreError::KeyExchange(_))));
        let shown =
            crate::net::tls::check_key_exchange(checked, &[], || connect_as(NAME, port, &[], &[]))
                .await;
        assert_eq!(name_mismatch(shown), mismatch);
        // Once it's trusted, the probe finds DHE.
        let trusted = [mismatch.exception()];
        let checked = connect_as(NAME, port, &trusted, &[]).await;
        let offered = crate::net::tls::check_key_exchange(checked, &[], || {
            connect_as(NAME, port, &trusted, &[])
        })
        .await
        .unwrap_err();
        assert_eq!(failure(&offered), KeyExchangeFailure::DheAvailable);
        connect_as(NAME, port, &trusted, &entry).await.unwrap();
    }

    #[tokio::test]
    async fn an_allowed_server_resumes_no_tls12_session() {
        use crate::net::tls::{KeyExchanges, account_verifier, key_exchange_config};
        use rustls::HandshakeKind;
        let (port, _received) = serve(dhe_only(&SINA)).await;
        let ours = key_exchange_config(account_verifier(ROOT).unwrap(), KeyExchanges::WithDhe);
        // The same configuration with rustls's default resumption, which
        // the server takes up.
        let mut resuming = ours.clone();
        resuming.resumption = rustls::client::Resumption::default();
        let second_handshake = async |config: rustls::ClientConfig| {
            let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
            let mut kinds = Vec::new();
            for _ in 0..2 {
                let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                let mut tls = handshake(&connector, tcp, HOST).await.unwrap();
                kinds.push(tls.get_ref().1.handshake_kind());
                tls.shutdown().await.unwrap();
            }
            kinds
        };
        assert_eq!(
            second_handshake(resuming).await,
            [Some(HandshakeKind::Full), Some(HandshakeKind::Resumed)]
        );
        assert_eq!(
            second_handshake(ours).await,
            [Some(HandshakeKind::Full), Some(HandshakeKind::Full)]
        );
    }

    /// `openssl s_server` with Sina's parameters, for one connection: TLS 1.2
    /// with DHE_RSA_WITH_AES_128_GCM_SHA256 alone, sending back each line it
    /// receives reversed. Stopped on drop.
    struct OpenSslServer {
        child: std::process::Child,
        port: u16,
    }

    impl OpenSslServer {
        fn start(openssl: &str) -> Self {
            use std::io::BufRead;
            let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/");
            let mut child = std::process::Command::new(openssl)
                .current_dir(fixtures)
                .args([
                    "s_server",
                    "-accept",
                    "127.0.0.1:0",
                    "-naccept",
                    "1",
                    "-rev",
                ])
                .args(["-tls1_2", "-cipher", "DHE-RSA-AES128-GCM-SHA256"])
                .args(["-dhparam", "sina-dh2048.pem"])
                .args(["-cert", "inspected-server.pem", "-key", "server-key.pem"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{openssl}: {error}"));
            // It names the port it listens on: "ACCEPT 127.0.0.1:<port>".
            let stdout = child.stdout.take().unwrap();
            let (sent, received) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(stdout)
                    .lines()
                    .map_while(Result::ok)
                {
                    if let Some(port) = line.strip_prefix("ACCEPT 127.0.0.1:") {
                        let _ = sent.send(port.parse::<u16>().unwrap());
                    }
                }
            });
            let port = received
                .recv_timeout(Duration::from_secs(20))
                .expect("openssl s_server listens");
            Self { child, port }
        }
    }

    impl Drop for OpenSslServer {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// The key exchange against another implementation, OpenSSL, on the
    /// wire: every other handshake test runs this one at both ends. Set
    /// FLECTAR_TEST_OPENSSL to an openssl binary, as CI's Test job does.
    #[tokio::test]
    async fn openssl_agrees_on_the_key() {
        let Ok(openssl) = std::env::var("FLECTAR_TEST_OPENSSL") else {
            eprintln!("skipped: set FLECTAR_TEST_OPENSSL to an openssl binary");
            return;
        };
        // A probe finds DHE with these parameters.
        let server = OpenSslServer::start(&openssl);
        let found =
            crate::net::tls::probe_key_exchange(HOST, server.port, connect(ROOT, server.port, &[]))
                .await
                .unwrap_err();
        assert_eq!(failure(&found), KeyExchangeFailure::DheAvailable);
        drop(server);
        // Allowed, both ends derive the same keys: the server reads what was
        // sent, and what it sends back reads.
        let server = OpenSslServer::start(&openssl);
        let mut tls = connect(ROOT, server.port, &allowed(server.port))
            .await
            .unwrap();
        assert_eq!(
            tls.get_ref().1.negotiated_cipher_suite().unwrap().suite(),
            CipherSuite::TLS_DHE_RSA_WITH_AES_128_GCM_SHA256
        );
        tls.write_all(b"a1 NOOP\n").await.unwrap();
        let mut reply = [0; 8];
        tokio::time::timeout(Duration::from_secs(10), tls.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&reply, b"POON 1a\n");
    }
}
